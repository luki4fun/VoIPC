//! Back from the browser: the ticket's flow done, and what it ends in (a sign-up, a claim, a
//! sign-in) once the app comes back for it.

use super::pairing::pair;
use super::*;
use crate::accounts::db::provider::{Outcome, Stage, CHOICE_WAIT, ENDED, FLOW_LIFE, NOT_YET};

const NO_ACCOUNT: &str =
    "No account here uses that sign-in. Make one with an invite, or sign in another way and link it in your account panel.";

// ── Back from the browser ─────────────────────────────────────────────────

/// Whether the browser is through with this ticket's flow. `Err`: there is none.
pub(in super::super) fn ready(relay: &Relay, ticket: &[u8]) -> Result<bool, String> {
    let ticket: [u8; 32] = ticket.try_into().map_err(|_| ENDED.to_string())?;
    relay
        .providers
        .by_ticket
        .get(&ticket)
        .filter(|f| f.started.elapsed() <= FLOW_LIFE)
        .map(|f| matches!(f.stage, Stage::Done(_)))
        .ok_or_else(|| ENDED.to_string())
}

/// `AccountStart::ProviderResume`.
#[allow(clippy::too_many_arguments)]
pub(in super::super) async fn resume<S: AsyncRead + AsyncWrite + Unpin>(
    state: &ServerState,
    relay: &Relay,
    stream: &mut S,
    buf: &mut BytesMut,
    ticket: &[u8],
    invite: Option<&str>,
    ctx: &l4f_accounts::service::Ctx,
    ip: IpAddr,
    answers: &mut u32,
    binding: Option<[u8; voipc_crypto::bind::BIND_LEN]>,
) -> Result<SignedIn, String> {
    let ticket: [u8; 32] = ticket.try_into().map_err(|_| ENDED.to_string())?;
    let not_yet = relay
        .providers
        .by_ticket
        .get(&ticket)
        .map(|f| f.started.elapsed() <= FLOW_LIFE && !matches!(f.stage, Stage::Done(_)));
    match not_yet {
        None => return Err(ENDED.into()),
        Some(true) => {
            step(stream, AuthStep::ProviderPending).await?;
            return Err(NOT_YET.into());
        }
        Some(false) => {}
    }
    let flow = relay.providers.remove(&ticket).ok_or(ENDED)?;
    if flow.started.elapsed() > FLOW_LIFE {
        return Err(ENDED.into());
    }
    let session = match flow.stage {
        Stage::Done(Outcome::Signed(LoginStep::Done(session))) => session,
        Stage::Done(Outcome::Signed(LoginStep::NeedMfa(pending))) => {
            second_factor(relay, stream, buf, ctx, pending, answers, ip).await?
        }
        Stage::Done(Outcome::Signup { cookie }) => {
            // A link that ran out is no reason to turn someone away where anyone
            // may sign up: they only do not get what it would have given
            let invite = usable_invite(relay, invite).await;
            signup(relay, stream, buf, ctx, &cookie, invite, answers, ip).await?
        }
        Stage::Done(Outcome::NoAccount { cookie }) => {
            let Some(invite) = invite else {
                return Err(NO_ACCOUNT.into());
            };
            if links::is_link_code(invite) && !relay.link_usable(invite).await.unwrap_or(false) {
                return Err(links::GONE.into());
            }
            signup(relay, stream, buf, ctx, &cookie, Some(invite), answers, ip).await?
        }
        Stage::Done(Outcome::Failed(reason)) => return Err(reason),
        _ => return Err(ENDED.into()),
    };
    let token = session.token.clone();
    let r = finish(
        state, relay, stream, buf, ctx, session, answers, ip, binding,
    )
    .await;
    if r.is_err() {
        let _ = relay.accounts.logout(&token).await;
    }
    r
}

async fn usable_invite<'a>(relay: &Relay, invite: Option<&'a str>) -> Option<&'a str> {
    let invite = invite?;
    if links::is_link_code(invite) && !relay.link_usable(invite).await.unwrap_or(false) {
        return None;
    }
    Some(invite)
}

/// The provider knows this person and nobody here does, and sign-up is open or they
/// hold an invite: a link, or a code an admin made.
#[allow(clippy::too_many_arguments)]
async fn signup<S: AsyncRead + AsyncWrite + Unpin>(
    relay: &Relay,
    stream: &mut S,
    buf: &mut BytesMut,
    ctx: &l4f_accounts::service::Ctx,
    cookie: &str,
    invite: Option<&str>,
    answers: &mut u32,
    ip: IpAddr,
) -> Result<NewSession, String> {
    let suggestion = relay
        .accounts
        .oauth_signup_suggestion(cookie)
        .ok_or(ENDED)?;
    let mut problem = String::new();
    loop {
        let cfg = relay.accounts.host.config();
        let ch = pow::issue(
            &relay.pow_key,
            cfg.signup.pow_maxnumber,
            cfg.signup.pow_ttl_minutes.saturating_mul(60),
        );
        let challenge = PowChallenge {
            altcha: serde_json::to_string(&ch).map_err(|e| e.to_string())?,
            ts: pow::stamp(&relay.pow_key, util::now_secs()),
        };
        step(
            stream,
            AuthStep::ProviderSignup {
                relay_id: relay.relay_id,
                suggestion: suggestion.clone(),
                problem,
                pow: challenge,
            },
        )
        .await?;
        let AuthContinue::ProviderSignup { name, altcha, ts } =
            next(stream, buf, CHOICE_WAIT, answers).await?
        else {
            return Err(unexpected());
        };
        if altcha.is_empty() {
            return Err("The sign-up puzzle was not solved.".into());
        }
        // Asked again, as for a name that is taken; a shape, so it tells nothing (W1-30)
        if super::super::placeholder::kept_for_the_move(&name) {
            problem = super::super::placeholder::KEPT_FOR_THE_MOVE.to_string();
            continue;
        }
        let proof = pow::Proof {
            altcha: &altcha,
            ts: &ts,
            ..Default::default()
        };
        let _work = relay
            .pending_slot(ip)
            .await
            .ok_or_else(|| BUSY.to_string())?;
        if let Some(code) = invite.filter(|c| links::is_link_code(c)) {
            let how = links::How::Provider(cookie);
            match links::register(relay, ctx, code, &name, how, &altcha, &ts).await {
                Ok(session) => return Ok(session),
                Err(links::Refused::Name(text)) => problem = text,
                Err(links::Refused::End(text)) => return Err(text),
            }
            continue;
        }
        let made = match invite {
            Some(code) => {
                relay
                    .accounts
                    .oauth_signup_invite(ctx, cookie, code, &name)
                    .await
            }
            None => relay.accounts.oauth_signup(ctx, cookie, &name, proof).await,
        };
        match made {
            Ok(session) => return Ok(session),
            Err(
                e @ (l4f_accounts::service::Error::UsernameTaken
                | l4f_accounts::service::Error::Invalid(_)),
            ) => problem = e.message().to_string(),
            Err(e) => return Err(e.message().to_string()),
        }
    }
}

/// The account's first vault, written whole or not at all. One at a time: nobody
/// but a provider's sign-in does this, and it is over in a few writes.
pub(crate) async fn claim(
    relay: &Relay,
    user: AccountId,
    name: &str,
    identity_key: &[u8],
    vault: &[VaultBlob],
) -> Result<(), String> {
    let gone = || "Something went wrong. Please try again.".to_string();
    if identity_key.is_empty() || identity_key.len() > 64 {
        return Err("malformed identity key".into());
    }
    if vault.len() as i64 > VAULT_MAX_ITEMS
        || vault.iter().map(|b| b.v.len()).sum::<usize>() > VAULT_TOTAL_BYTES
    {
        return Err("The new vault is too big.".into());
    }
    if let Some(reason) = vault.iter().find_map(|b| vault_item_ok(&b.k, &b.v).err()) {
        return Err(reason.into());
    }
    if !vault
        .iter()
        .any(|b| b.k == SLOT_RESET && b.v.len() == RESET_KEY_LEN)
    {
        return Err(unexpected());
    }
    let _one = relay.claiming.lock().await;
    if relay.identity(user).await.map_err(|_| gone())?.is_some() {
        return Err(
            "This account was opened just now, somewhere else. The key this device showed does \
             not count: the one from the device where it opened does."
                .into(),
        );
    }
    // A vault is bound to the name it was made under, which the relay cannot read: one
    // made for a name since changed would look fine and never open. A sweep may also have
    // taken the account.
    let now = relay
        .store()
        .user_by_id(user)
        .await
        .map_err(|_| gone())?
        .ok_or_else(gone)?;
    if now.username != name {
        return Err("This account's name changed just now. Sign in again.".into());
    }
    // Whatever this account came to hold, it was not given to whoever is opening it. Ahead of
    // anything written: a claim refused here leaves it as it was.
    if let Err(e) = relay.hold_power(user).await {
        warn!(user = %user.hex(), "a claim refused: {e:#}");
        return Err(gone());
    }
    // What a claim that died halfway left, which nobody could open, and what an identity
    // before it endorsed in the group key (`reclaim` in the shell reaches no live group)
    relay.gk_identity_reset(&user.0).await;
    for ns in [VAULT_NS, PINS_NS, GK_NS] {
        relay
            .store()
            .delete_blobs(user, ns)
            .await
            .map_err(|_| gone())?;
    }
    for b in vault {
        match relay
            .store()
            .put_blob(user, VAULT_NS, &b.k, &b.v, 0, relay.quota)
            .await
        {
            Ok(l4f_accounts::store::PutBlob::Done(_)) => {}
            other => {
                warn!("storing a claimed account's vault: {other:?}");
                let _ = relay.store().delete_blobs(user, VAULT_NS).await;
                return Err(gone());
            }
        }
    }
    relay
        .claim_done(user, identity_key)
        .await
        .map_err(|_| gone())
}

/// The first sign-in to an account the move made: the name it came with is Discord's, and
/// the person may take another. `ProviderSignup` asks, as for a new account: the machine
/// takes it before `ProviderSigned`. Its puzzle is the smallest there is and is never
/// checked, since this spends no sign-up. Within what the connection's answers allow:
/// past that, a new sign-in starts over.
async fn pick_name<S: AsyncRead + AsyncWrite + Unpin>(
    relay: &Relay,
    stream: &mut S,
    buf: &mut BytesMut,
    ctx: &l4f_accounts::service::Ctx,
    user: &mut User,
    answers: &mut u32,
    ip: IpAddr,
) -> Result<(), String> {
    let mut problem = String::new();
    loop {
        let ttl = relay.accounts.host.config().signup.pow_ttl_minutes;
        let ch = pow::issue(&relay.pow_key, 1, ttl.saturating_mul(60));
        let challenge = PowChallenge {
            altcha: serde_json::to_string(&ch).map_err(|e| e.to_string())?,
            ts: pow::stamp(&relay.pow_key, util::now_secs()),
        };
        step(
            stream,
            AuthStep::ProviderSignup {
                relay_id: relay.relay_id,
                suggestion: user.username.clone(),
                problem,
                pow: challenge,
            },
        )
        .await?;
        let AuthContinue::ProviderSignup { name, .. } =
            next(stream, buf, CHOICE_WAIT, answers).await?
        else {
            return Err(unexpected());
        };
        if name.trim().eq_ignore_ascii_case(&user.username) {
            return Ok(());
        }
        let _work = relay
            .pending_slot(ip)
            .await
            .ok_or_else(|| BUSY.to_string())?;
        match relay.placeholder_rename(ctx, user.id, &name).await? {
            Ok(new) => {
                user.username = new;
                return Ok(());
            }
            Err(text) => problem = text,
        }
    }
}

/// From a provider's sign-in to the keys: the same end as `super::finish`, except
/// that the vault has to be opened before anything else happens, and an identity
/// is never replaced here.
#[allow(clippy::too_many_arguments)]
async fn finish<S: AsyncRead + AsyncWrite + Unpin>(
    state: &ServerState,
    relay: &Relay,
    stream: &mut S,
    buf: &mut BytesMut,
    ctx: &l4f_accounts::service::Ctx,
    session: NewSession,
    answers: &mut u32,
    ip: IpAddr,
    binding: Option<[u8; voipc_crypto::bind::BIND_LEN]>,
) -> Result<SignedIn, String> {
    let gone = || "Something went wrong. Please try again.".to_string();
    let work = || async { relay.pending_slot(ip).await.ok_or_else(|| BUSY.to_string()) };
    let (mut user, info, scopes, blobs, known) = {
        let _work = work().await?;
        let (user, info, scopes) = relay
            .accounts
            .session_from_token(&session.token, util::now())
            .await
            .map_err(|_| gone())?
            .ok_or_else(gone)?;
        let blobs = relay.vault(user.id).await.map_err(|_| gone())?;
        let known = relay.identity(user.id).await.map_err(|_| gone())?;
        (user, info, scopes, blobs, known)
    };
    let claim_it = known.is_none();
    if claim_it && relay.placeholder_open(user.id).await.map_err(|_| gone())? {
        pick_name(relay, stream, buf, ctx, &mut user, answers, ip).await?;
    }
    let challenge: [u8; 32] = rand::random();
    step(
        stream,
        AuthStep::ProviderSigned {
            relay_id: relay.relay_id,
            name: user.username.clone(),
            claim: claim_it,
            has_password: user.has_password,
            challenge: challenge.to_vec(),
            // Never the password slot: with it anyone could guess the password offline
            blobs: blobs.into_iter().filter(|b| b.k != "slot.pass").collect(),
        },
    )
    .await?;

    let identity_key = loop {
        match next(stream, buf, CHOICE_WAIT, answers).await? {
            AuthContinue::Claim {
                identity_key,
                vault,
            } if claim_it => {
                let _work = work().await?;
                claim(relay, user.id, &user.username, &identity_key, &vault).await?;
                info!(user = %user.id.hex(), "account claimed through a provider");
                break identity_key;
            }
            // Only the bound proof (22): an unbound one is what a server passing the
            // sign-in on would hold (W1-24)
            AuthContinue::ProviderProofBound { signature, web } if !claim_it => {
                let key = known.as_deref().ok_or_else(unexpected)?;
                let Some(b) = voipc_crypto::bind::Binding::claimed(web, binding) else {
                    return Err(super::super::NOT_THIS_CONNECTION.into());
                };
                if !voipc_crypto::account::provider_proof_bound_ok(
                    key,
                    &relay.relay_id,
                    &user.username,
                    &challenge,
                    &b,
                    &signature,
                ) {
                    info!(user = %user.id.hex(), "provider proof refused: not this account's, or not made on this connection");
                    return Err(
                        "That does not open this account, or the sign-in was not made \
                                on this connection."
                            .into(),
                    );
                }
                break key.to_vec();
            }
            AuthContinue::PairStart { commitment } if !claim_it => {
                pair(state, relay, stream, buf, user.id, commitment, answers).await?;
            }
            _ => return Err(unexpected()),
        }
    };

    let AuthContinue::Keys {
        identity_key: sent,
        prekey_bundle,
        reset_identity: _,
    } = next(stream, buf, STEP_WAIT, answers).await?
    else {
        return Err(unexpected());
    };
    // Never replaced here, `reset_identity` or not
    if sent != identity_key {
        return Err("This device's identity key is not your account's.".into());
    }
    let _work = work().await?;
    let account = relay.info_of(&user, &scopes).await.map_err(|_| gone())?;
    let standing = relay.standing(&user, &scopes).await.map_err(|_| gone())?;
    info!(user = %user.id.hex(), method = %info.method, "account signed in");
    Ok(SignedIn {
        user,
        token: session.token,
        info,
        scopes,
        standing,
        account,
        identity_key,
        prekey_bundle,
        vault_proven: true,
        by_secret: false,
    })
}
