//! Signing in on the wire: the steps an `AccountStart` takes (login, device key, reset,
//! provider, register), the second factor, and finishing into a session.

use super::*;

/// The derived secret is 32 bytes; l4f stores it as if it were a password.
pub(super) const SECRET_LEN: usize = 32;

/// Sign-in answers a connection may send before it is dropped: a mistyped
/// code or two, not a guessing loop (l4f limits wrong codes per account too).
pub(super) const MAX_CONTINUES: u32 = 6;

/// A person typing a code from their phone.
pub(super) const TOTP_WAIT: Duration = Duration::from_secs(120);

/// The proof of work and making a vault.
pub(super) const REGISTER_WAIT: Duration = Duration::from_secs(60);

/// Closes a connection that only asked something (`AccountStart::Providers`,
/// `Provider`); its `AuthStep` was the answer.
pub(super) const ANSWERED: &str = "Answered.";

/// What a sign-in hears when no permit is free.
pub const BUSY: &str = "the server is busy signing people in — try again in a moment";

/// A device-key sign-in's connection is up: the keyholder entries it makes are its device's
/// (`Groups::set_device`), which `DeviceForget` then removes (plan 2d).
pub(super) fn gk_device_at_connect(state: &ServerState, session_id: u32) {
    let Some(relay) = state.accounts.as_ref().filter(|_| state.gk.on) else {
        return;
    };
    let token = state
        .sessions
        .get(&session_id)
        .and_then(|s| s.account.as_ref().map(|a| a.token.clone()));
    if let Some((_, (device, _))) = token.and_then(|t| relay.devkey_signins.remove(&t)) {
        state.gk.set_device(session_id, device);
    }
}

/// The derived secret as l4f's password field: base64url, 43 characters.
pub(super) fn secret_text(secret: &[u8]) -> Result<String, String> {
    if secret.len() != SECRET_LEN {
        return Err("malformed sign-in secret".into());
    }
    Ok(util::b64u(secret))
}

/// A connection that signed in to an account.
pub struct SignedIn {
    pub user: User,
    pub token: String,
    pub info: SessionInfo,
    pub scopes: Vec<String>,
    pub standing: Standing,
    pub account: AccountInfo,
    pub identity_key: Vec<u8>,
    pub prekey_bundle: PreKeyBundleData,
    /// This connection's device opened the vault (`AccountSession::vault_proven`).
    pub vault_proven: Option<std::time::Instant>,
    /// This connection signed in with the password's secret, or proved it again since
    /// (`confirm_again`): it may move the password to its login key
    /// (`AccountRequest::LoginKeySet` without a slot), once.
    pub by_secret: bool,
    /// The device it signed in as, by its key (`AccountSession::device`).
    pub device: Option<Vec<u8>>,
    /// The app came back by itself: `take_name` leaves another device's session alone.
    pub auto: bool,
}

pub(super) async fn send<S: AsyncWrite + Unpin>(
    stream: &mut S,
    msg: &ServerMessage,
) -> Result<(), String> {
    crate::session::write_msg(stream, msg)
        .await
        .map_err(|_| "connection lost during sign-in".to_string())
}

pub(super) async fn step<S: AsyncWrite + Unpin>(stream: &mut S, s: AuthStep) -> Result<(), String> {
    send(stream, &ServerMessage::AuthStep(s)).await
}

/// The client's next sign-in answer, within `wait`.
pub(super) async fn next<S: AsyncRead + Unpin>(
    stream: &mut S,
    buf: &mut BytesMut,
    wait: Duration,
    answers: &mut u32,
) -> Result<AuthContinue, String> {
    *answers += 1;
    if *answers > MAX_CONTINUES {
        return Err("Too many sign-in attempts on one connection.".into());
    }
    let payload = crate::session::read_frame(stream, buf, wait)
        .await
        .map_err(|e| match e {
            crate::session::NoFrame::TimedOut => "Sign-in timed out.".to_string(),
            crate::session::NoFrame::Malformed => "malformed frame".to_string(),
            crate::session::NoFrame::Closed => "connection closed during sign-in".to_string(),
        })?;
    match decode_client_msg(&payload) {
        Ok(ClientMessage::AuthContinue(c)) => Ok(c),
        _ => Err("unexpected message during sign-in".into()),
    }
}

pub(super) fn unexpected() -> String {
    "unexpected sign-in step".into()
}

/// l4f's credential kind for a device key (`devkey_add`).
pub(super) const DEVKEY_KIND: &str = "devkey";

/// A proof bound to another connection than this one: a server between the app and this
/// relay passed it on (W1-24), or the device's key is gone.
pub(crate) const NOT_THIS_CONNECTION: &str = voipc_crypto::bind::NOT_THIS_CONNECTION;

/// A device key this relay does not have (any more: a new password, codes turned on or reset,
/// 90 days unused). The apps open the password form on "not remembered".
const NOT_REMEMBERED: &str =
    "This device is not remembered here any more. Sign in with your password.";

/// What an app's own reconnect hears while the account is signed in on another device. The app
/// goes by these words.
pub(crate) const IN_USE_ELSEWHERE: &str = "You are signed in on another device.";

/// Whether the account is live on another device than `device`. A session that has not said
/// which device it is (signed in with the password, its key not added yet) is another one, and
/// so is one that holds the account and is not listed yet: it signed in this very moment.
pub(crate) fn in_use_elsewhere(state: &ServerState, user: &[u8; 16], device: &[u8]) -> bool {
    let Some(sid) = state.account_sessions.get(user).map(|s| *s) else {
        return false;
    };
    let same = state.sessions.get(&sid).is_some_and(|s| {
        let live = s.account.as_ref().and_then(|a| a.device.as_deref());
        live == Some(device)
    });
    !same
}

/// Runs an account sign-in on a connection whose `Authenticate` named one, up
/// to the keys. `Err` is the reason for the client (`AuthError`). A session
/// made on the way is ended again when a later step fails. `auto`: the app came back by
/// itself, which never takes the account from another device.
#[allow(clippy::too_many_arguments)]
pub async fn sign_in<S: AsyncRead + AsyncWrite + Unpin>(
    state: &ServerState,
    relay: &Relay,
    stream: &mut S,
    buf: &mut BytesMut,
    name: &str,
    start: AccountStart,
    ip: IpAddr,
    app_version: &str,
    auto: bool,
    binding: Option<[u8; voipc_crypto::bind::BIND_LEN]>,
) -> Result<SignedIn, String> {
    let ctx = relay.ctx(ip, app_version);
    let mut answers = 0u32;
    let mut registered = false;
    let mut by_secret = false;
    let mut device = None;
    // What the long steps take; the short ones below still take the handles one by one
    let mut cx = Start {
        relay,
        stream: &mut *stream,
        buf: &mut *buf,
        name,
        ip,
        binding,
        ctx: &ctx,
        answers: &mut answers,
        by_secret: &mut by_secret,
    };
    let session: NewSession = match start {
        AccountStart::Login => login(&mut cx).await?,
        AccountStart::DeviceKey { device_id } => {
            device = Some(device_id.clone());
            device_key(state, &mut cx, device_id, auto).await?
        }
        AccountStart::Reset => {
            return reset(
                state,
                relay,
                stream,
                buf,
                name,
                &ctx,
                ip,
                &mut answers,
                binding,
            )
            .await
        }
        AccountStart::Providers => {
            let kinds = relay.provider_kinds();
            step(stream, AuthStep::Providers { kinds }).await?;
            return Err(ANSWERED.into());
        }
        AccountStart::Provider { kind } => {
            super::provider::provider_open(relay, stream, kind, ip, binding).await?;
            return Err(ANSWERED.into());
        }
        AccountStart::ProviderResume { ticket } => {
            return provider::back::resume(
                state,
                relay,
                stream,
                buf,
                &ticket,
                None,
                &ctx,
                ip,
                &mut answers,
                binding,
            )
            .await;
        }
        AccountStart::ProviderResumeInvited { ticket, invite } => {
            return provider::back::resume(
                state,
                relay,
                stream,
                buf,
                &ticket,
                Some(&invite),
                &ctx,
                ip,
                &mut answers,
                binding,
            )
            .await;
        }
        AccountStart::ProviderStatus { ticket } => {
            let answer = if provider::back::ready(relay, &ticket)? {
                AuthStep::ProviderReady
            } else {
                AuthStep::ProviderPending
            };
            step(stream, answer).await?;
            return Err(ANSWERED.into());
        }
        AccountStart::Register { invite } => {
            let s = register(&mut cx, invite).await?;
            registered = true;
            s
        }
    };
    let token = session.token.clone();
    let r = finish(
        relay,
        stream,
        buf,
        name,
        session,
        registered,
        &mut answers,
        ip,
    )
    .await
    .map(|s| SignedIn {
        by_secret,
        device,
        auto,
        ..s
    });
    if r.is_err() {
        let _ = relay.accounts.logout(&token).await;
    }
    r
}

/// What the long steps of one sign-in share (`login`, `device_key`, `register`): the
/// connection, and what they count and set on the way. `sign_in` makes it; each step reads it
/// back as the locals it had there.
struct Start<'a, S> {
    relay: &'a Relay,
    stream: &'a mut S,
    buf: &'a mut BytesMut,
    name: &'a str,
    ip: IpAddr,
    binding: Option<[u8; voipc_crypto::bind::BIND_LEN]>,
    ctx: &'a Ctx,
    /// Sign-in answers so far (`MAX_CONTINUES`).
    answers: &'a mut u32,
    /// Signed in with the password's secret (`SignedIn::by_secret`).
    by_secret: &'a mut bool,
}

/// A sign-in permit for `ip`, or `BUSY` when none is free.
async fn work_slot(relay: &Relay, ip: IpAddr) -> Result<super::relay::PendingSlot, String> {
    relay.pending_slot(ip).await.ok_or_else(|| BUSY.to_string())
}

/// `AccountStart::Login`: by the login key where the account has one, else by the password's
/// secret, then the second factor if it asks for one.
async fn login<S: AsyncRead + AsyncWrite + Unpin>(
    cx: &mut Start<'_, S>,
) -> Result<NewSession, String> {
    let relay = cx.relay;
    let stream = &mut *cx.stream;
    let buf = &mut *cx.buf;
    let name = cx.name;
    let ip = cx.ip;
    let binding = cx.binding;
    let ctx = cx.ctx;
    let answers = &mut *cx.answers;
    let by_secret = &mut *cx.by_secret;
    let work = || work_slot(relay, ip);
    // An account whose password is its login key (22) proves it over this connection, and
    // one that has not moved yet sends its secret, as before. A name nobody has, or whose
    // account nobody has opened, is answered like the first: the answer does not say so
    let keyed = {
        let _work = work().await?;
        match scope::normalize_username(name, &[]) {
            Ok(clean) => match relay.store().user_by_username(&clean).await {
                Ok(Some(u)) if u.has_password => {
                    relay.accounts.hostkey(u.id).await.ok().flatten().is_some()
                }
                _ => true,
            },
            Err(_) => false,
        }
    };
    let login = if keyed {
        // Kept here and never sent, as for a device key
        let nonce: [u8; 16] = rand::random();
        let challenge = relay.accounts.hostkey_challenge(None, &nonce);
        step(
            stream,
            AuthStep::KeyChallenge {
                relay_id: relay.relay_id,
                challenge: challenge.clone(),
            },
        )
        .await?;
        let AuthContinue::KeySig { signature, web } = next(stream, buf, STEP_WAIT, answers).await?
        else {
            return Err(unexpected());
        };
        let Some(b) = Binding::claimed(web, binding) else {
            return Err(NOT_THIS_CONNECTION.into());
        };
        let _work = work().await?;
        relay
            .accounts
            .login_hostkey(ctx, name, &challenge, &nonce, None, |key| {
                voipc_crypto::bind::login_ok(key, &relay.relay_id, name, &challenge, &b, &signature)
            })
            .await
    } else {
        step(
            stream,
            AuthStep::Salt {
                relay_id: relay.relay_id,
                pow: None,
            },
        )
        .await?;
        let AuthContinue::Secret { auth_secret } = next(stream, buf, STEP_WAIT, answers).await?
        else {
            return Err(unexpected());
        };
        let pw = secret_text(&auth_secret)?;
        let _work = work().await?;
        *by_secret = true;
        relay.accounts.login_password(ctx, name, &pw, None).await
    };
    Ok(match login {
        Ok(LoginStep::Done(s)) => s,
        Ok(LoginStep::NeedMfa(pending)) => {
            second_factor(relay, stream, buf, ctx, pending, answers, ip).await?
        }
        Err(e) => return Err(e.message().into()),
    })
}

/// `AccountStart::DeviceKey`: the device's own key, over this connection.
async fn device_key<S: AsyncRead + AsyncWrite + Unpin>(
    state: &ServerState,
    cx: &mut Start<'_, S>,
    device_id: Vec<u8>,
    auto: bool,
) -> Result<NewSession, String> {
    let ip = cx.ip;
    let relay = cx.relay;
    let stream = &mut *cx.stream;
    let buf = &mut *cx.buf;
    let binding = cx.binding;
    let ctx = cx.ctx;
    let answers = &mut *cx.answers;
    let work = || work_slot(relay, ip);
    // Kept here and never sent: a challenge replayed on another
    // connection, even after a restart, carries the wrong nonce.
    let nonce: [u8; 16] = rand::random();
    let challenge = relay.accounts.devkey_challenge(None, &nonce);
    step(
        stream,
        AuthStep::DeviceChallenge {
            relay_id: relay.relay_id,
            challenge: challenge.clone(),
        },
    )
    .await?;
    // Only the bound answer (22): an unbound one is what a server passing the
    // sign-in on would hold (W1-24)
    let AuthContinue::DeviceSigBound {
        signature,
        bind,
        web,
    } = next(stream, buf, STEP_WAIT, answers).await?
    else {
        return Err(unexpected());
    };
    let _work = work().await?;
    // Before l4f makes a session: the device's own key over this connection
    let known = relay
        .store()
        .credential(DEVKEY_KIND, &device_id)
        .await
        .map_err(|e| e.to_string())?
        .and_then(|c| Some((c.user_id, c.public_key?)));
    // Nothing to hold the answer to, which says nothing about the connection
    let Some((user, key)) = known else {
        return Err(NOT_REMEMBERED.into());
    };
    let bound = Binding::claimed(web, binding).is_some_and(|b| {
        voipc_crypto::bind::devkey_ok(&key, &relay.relay_id, &device_id, &challenge, &b, &bind)
    });
    if !bound {
        // An operator's one sign of a proxy that ends TLS in front of the relay, or of
        // a server passing sign-ins on (rc.2 device run: this said nothing)
        info!("device key sign-in refused: not made on this connection");
        return Err(NOT_THIS_CONNECTION.into());
    }
    // Before a session is made of it: an app that waits for its turn asks again and again
    if auto && in_use_elsewhere(state, &user.0, &device_id) {
        return Err(IN_USE_ELSEWHERE.into());
    }
    let session = relay
        .accounts
        .devkey_login(ctx, &challenge, &nonce, &device_id, &signature)
        .await
        .map_err(|e| e.message().to_string())?;
    relay.devkey_signed_in(&session.token, device_id);
    Ok(session)
}

/// `AccountStart::Register`: a new account by the password's login key, its vault with it.
async fn register<S: AsyncRead + AsyncWrite + Unpin>(
    cx: &mut Start<'_, S>,
    invite: Option<String>,
) -> Result<NewSession, String> {
    let ip = cx.ip;
    let relay = cx.relay;
    let stream = &mut *cx.stream;
    let buf = &mut *cx.buf;
    let name = cx.name;
    let ctx = cx.ctx;
    let answers = &mut *cx.answers;
    let work = || work_slot(relay, ip);
    // A shape, so it says nothing about who is here (W1-30)
    if placeholder::kept_for_the_move(name) {
        return Err(placeholder::KEPT_FOR_THE_MOVE.into());
    }
    let invite = invite.filter(|c| !c.trim().is_empty());
    if invite.is_none() && relay.registration != RegistrationMode::Open {
        return Err("Making an account here needs an invite.".into());
    }
    // A link is told from a code by its length. Many people use one, so
    // unlike a code it does not stand in for the proof of work
    let linked = invite.as_deref().filter(|c| links::is_link_code(c));
    if let Some(code) = linked {
        if !relay.link_usable(code).await.unwrap_or(false) {
            return Err(links::GONE.into());
        }
    }
    let pow = if invite.is_none() || linked.is_some() {
        let cfg = relay.accounts.host.config();
        let ch = pow::issue(
            &relay.pow_key,
            cfg.signup.pow_maxnumber,
            cfg.signup.pow_ttl_minutes.saturating_mul(60),
        );
        Some(PowChallenge {
            altcha: serde_json::to_string(&ch).map_err(|e| e.to_string())?,
            ts: pow::stamp(&relay.pow_key, util::now_secs()),
        })
    } else {
        None
    };
    step(
        stream,
        AuthStep::Salt {
            relay_id: relay.relay_id,
            pow,
        },
    )
    .await?;
    // The password's login key, never its secret (22)
    let AuthContinue::RegisterKey {
        login_key,
        altcha,
        ts,
        vault,
    } = next(stream, buf, REGISTER_WAIT, answers).await?
    else {
        return Err(unexpected());
    };
    let login_key: [u8; 32] = login_key.try_into().map_err(|_| unexpected())?;
    if vault.len() as i64 > VAULT_MAX_ITEMS
        || vault.iter().map(|b| b.v.len()).sum::<usize>() > VAULT_TOTAL_BYTES
    {
        return Err("The new vault is too big.".into());
    }
    if let Some(reason) = vault.iter().find_map(|b| vault_item_ok(&b.k, &b.v).err()) {
        return Err(reason.into());
    }
    // The reset key, which only the recovery key derives: a reset is
    // checked against it, never against what a device holds (S-006)
    if !vault
        .iter()
        .any(|b| b.k == SLOT_RESET && b.v.len() == RESET_KEY_LEN)
    {
        return Err(unexpected());
    }
    let _work = work().await?;
    let s = if let Some(code) = invite.as_deref().filter(|c| links::is_link_code(c)) {
        links::register(
            relay,
            ctx,
            code,
            name,
            links::How::HostKey(&login_key),
            &altcha,
            &ts,
        )
        .await
        .map_err(links::Refused::text)?
    } else {
        match &invite {
            Some(code) => {
                let form = InviteForm {
                    code,
                    username: name,
                    password: "",
                    email: None,
                    display_name: None,
                };
                relay
                    .accounts
                    .register_invite_hostkey(ctx, form, &login_key)
                    .await
            }
            None => {
                // l4f takes an empty one as a browser without JavaScript;
                // every VoIPC client solves the puzzle.
                if altcha.is_empty() {
                    return Err("The sign-up puzzle was not solved.".into());
                }
                let proof = pow::Proof {
                    altcha: &altcha,
                    ts: &ts,
                    ..Default::default()
                };
                let form = RegisterForm {
                    username: name,
                    password: "",
                    email: None,
                    display_name: None,
                    proof,
                };
                relay.accounts.register_hostkey(ctx, form, &login_key).await
            }
        }
        .map_err(|e| e.message().to_string())?
    };
    for b in &vault {
        // Anything but a write (over quota, a conflict) is a failure
        // too: an account without its vault cannot be opened on
        // another device, nor on this one after a reinstall
        // (1.0 audit H1-06)
        match relay
            .store()
            .put_blob(s.info.user_id, VAULT_NS, &b.k, &b.v, 0, relay.quota)
            .await
        {
            Ok(l4f_accounts::store::PutBlob::Done(_)) => {}
            other => {
                let _ = relay.accounts.logout(&s.token).await;
                warn!("storing a new account's vault: {other:?}");
                return Err("Something went wrong. Please try again.".into());
            }
        }
    }
    Ok(s)
}

/// A code from the authenticator app or a recovery code. A wrong one asks
/// again (another `NeedTotp`) until the connection's answers run out.
/// A forgotten password, set anew with the recovery key (`AccountStart::Reset`).
/// Ends with `ResetDone`, then an `Err` that closes the connection: the person
/// signs in with the new password, as on any other device.
#[allow(clippy::too_many_arguments)]
pub(super) async fn reset<S: AsyncRead + AsyncWrite + Unpin>(
    state: &ServerState,
    relay: &Relay,
    stream: &mut S,
    buf: &mut BytesMut,
    name: &str,
    ctx: &Ctx,
    ip: IpAddr,
    answers: &mut u32,
    binding: Option<[u8; voipc_crypto::bind::BIND_LEN]>,
) -> Result<SignedIn, String> {
    let gone = || "Something went wrong. Please try again.".to_string();
    let allowed = relay
        .resets
        .entry(voipc_relay_rate::limit_key(ip))
        .or_insert_with(|| voipc_relay_rate::RateLimiter::new(5.0, 1.0 / 180.0))
        .try_consume();
    if !allowed {
        return Err("Too many resets from your address. Try again later.".into());
    }
    let (user, identity, vault) = {
        let _work = relay
            .pending_slot(ip)
            .await
            .ok_or_else(|| BUSY.to_string())?;
        let Ok(clean) = scope::normalize_username(name, &[]) else {
            return Err("No account of that name.".into());
        };
        let user = relay
            .store()
            .user_by_username(&clean)
            .await
            .map_err(|_| gone())?
            .ok_or("No account of that name.")?;
        let identity = relay.identity(user.id).await.map_err(|_| gone())?;
        let vault = relay.vault(user.id).await.map_err(|_| gone())?;
        (user, identity, vault)
    };
    // Nobody has opened it: this answers as if someone had, since anyone can find out the
    // name exists (a guest asking for it hears so), and the two together would say that
    // nobody holds it yet.
    let Some(identity) = identity else {
        return decoy_reset(relay, stream, buf, user.id, answers).await;
    };
    // Never the password slot: with it anyone could guess the password offline
    let blobs: Vec<VaultBlob> = vault
        .iter()
        .filter(|b| b.k == "slot.recovery" || b.k == "item.identity")
        .cloned()
        .collect();
    if !blobs.iter().any(|b| b.k == "slot.recovery") {
        return decoy_reset(relay, stream, buf, user.id, answers).await;
    }
    let challenge: [u8; 32] = rand::random();
    let second_factor = l4f_accounts::service::has_second_factor(&user);
    step(
        stream,
        AuthStep::ResetChallenge {
            relay_id: relay.relay_id,
            challenge: challenge.to_vec(),
            blobs,
            second_factor,
        },
    )
    .await?;
    // Only the bound shape (22): over this connection and the new password's login key,
    // which goes in place of a secret (W1-24)
    let AuthContinue::ResetBound {
        signature,
        key_signature,
        login_key,
        pass_slot,
        totp,
        recovery_code,
        web,
    } = next(stream, buf, TOTP_WAIT, answers).await?
    else {
        return Err(unexpected());
    };
    let Some(b) = Binding::claimed(web, binding) else {
        return Err(NOT_THIS_CONNECTION.into());
    };
    let login_key: [u8; 32] = login_key.try_into().map_err(|_| unexpected())?;
    let _work = relay
        .pending_slot(ip)
        .await
        .ok_or_else(|| BUSY.to_string())?;
    // The answer may have taken two minutes: a recovery key replaced and codes turned on
    // since then count
    let user = relay
        .store()
        .user_by_id(user.id)
        .await
        .map_err(|_| gone())?
        .ok_or_else(gone)?;
    let vault = relay.vault(user.id).await.map_err(|_| gone())?;
    let second_factor = l4f_accounts::service::has_second_factor(&user);
    // An account with a reset key proves the recovery key itself; one made
    // before 1.3 has only its identity, which the vault's DEK opens too
    let proved = match vault.iter().find(|b| b.k == SLOT_RESET) {
        Some(reset_key) => voipc_crypto::account::reset_key_proof_bound_ok(
            &reset_key.v,
            &relay.relay_id,
            &user.username,
            &challenge,
            &login_key,
            &b,
            &key_signature,
        ),
        None => voipc_crypto::account::reset_proof_bound_ok(
            &identity,
            &relay.relay_id,
            &user.username,
            &challenge,
            &login_key,
            &b,
            &signature,
        ),
    };
    if !proved {
        return Err(NOT_THIS_KEY.into());
    }
    if pass_slot.len() != SLOT_LEN {
        return Err(unexpected());
    }
    if second_factor {
        let factor = match (&totp, &recovery_code) {
            (Some(code), _) => l4f_accounts::service::SecondFactor::Totp(code),
            (None, Some(code)) => l4f_accounts::service::SecondFactor::Recovery(code),
            (None, None) => {
                return Err(
                    "This account needs a code from the authenticator app, or a recovery code."
                        .into(),
                )
            }
        };
        relay
            .accounts
            .second_factor_check(ctx, &user, factor)
            .await
            .map_err(|e| e.message().to_string())?;
    }
    replace_pass_slot(relay, user.id, &vault, &pass_slot, || {
        relay.accounts.hostkey_set_as_host(ctx, user.id, &login_key)
    })
    .await?;
    info!(user = %user.id.hex(), "account password reset with the recovery key");
    sign_out_account(state, user.id).await;
    step(stream, AuthStep::ResetDone).await?;
    Err("Your password was reset. Sign in with the new one.".into())
}

/// What `reset` does for an account with no identity: the same steps as a real one, with
/// blobs no key opens, ending as a wrong key ends.
pub(super) async fn decoy_reset<S: AsyncRead + AsyncWrite + Unpin>(
    relay: &Relay,
    stream: &mut S,
    buf: &mut BytesMut,
    user: AccountId,
    answers: &mut u32,
) -> Result<SignedIn, String> {
    let challenge: [u8; 32] = rand::random();
    step(
        stream,
        AuthStep::ResetChallenge {
            relay_id: relay.relay_id,
            challenge: challenge.to_vec(),
            blobs: relay.decoy_blobs(user),
            second_factor: relay.decoy_codes(user),
        },
    )
    .await?;
    match next(stream, buf, TOTP_WAIT, answers).await? {
        AuthContinue::ResetBound { .. } => Err(NOT_THIS_KEY.into()),
        _ => Err(unexpected()),
    }
}

/// `slot.pass` and the password change together: the slot first
/// (compare-and-set), then `change`; the old slot goes back if the password
/// stayed as it was, so the vault keeps opening with whichever password signs
/// in. (A crash between the two is left to the recovery key.)
pub(crate) async fn replace_pass_slot<F, Fut>(
    relay: &Relay,
    user: AccountId,
    vault: &[VaultBlob],
    slot: &[u8],
    change: F,
) -> Result<(), String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<(), l4f_accounts::service::Error>>,
{
    let gone = || "Something went wrong. Please try again.".to_string();
    let old = vault.iter().find(|b| b.k == "slot.pass");
    let password = || relay.store().password_hash_of(user);
    let before = password().await.map_err(|_| gone())?;
    let written = match relay
        .store()
        .put_blob(
            user,
            VAULT_NS,
            "slot.pass",
            slot,
            old.map_or(0, |b| b.version),
            relay.quota,
        )
        .await
    {
        Ok(PutBlob::Done(v)) => v,
        _ => return Err(gone()),
    };
    if let Err(e) = change().await {
        // l4f writes the password first, then ends the devices and sessions that knew the
        // old one: an error there leaves the new password in place, and the new slot is its.
        // `NotFound` says it wrote nothing, since somebody else had changed the hash meanwhile
        // (a sign-in that made the old password's hash anew)
        let wrote = !matches!(e, l4f_accounts::service::Error::NotFound);
        if wrote && password().await.is_ok_and(|now| now != before) {
            let ended = async {
                let store = relay.store();
                store.delete_credentials_of(user, DEVKEY_KIND).await?;
                store.delete_sessions_of(user, None).await
            };
            return match ended.await {
                Ok(_) => Ok(()),
                Err(_) => Err(
                    "Your password was changed, but your other devices may still \
                     be signed in. Change it once more."
                        .into(),
                ),
            };
        }
        if let Some(old) = old {
            let _ = relay
                .store()
                .put_blob(user, VAULT_NS, "slot.pass", &old.v, written, relay.quota)
                .await;
        }
        return Err(e.message().to_string());
    }
    Ok(())
}

pub(super) async fn second_factor<S: AsyncRead + AsyncWrite + Unpin>(
    relay: &Relay,
    stream: &mut S,
    buf: &mut BytesMut,
    ctx: &Ctx,
    pending: NewSession,
    answers: &mut u32,
    ip: IpAddr,
) -> Result<NewSession, String> {
    let Ok(Some(user)) = relay.store().user_by_id(pending.info.user_id).await else {
        return Err("Wrong username or password.".into());
    };
    let r = async {
        loop {
            step(stream, AuthStep::NeedTotp).await?;
            let answer = next(stream, buf, TOTP_WAIT, answers).await?;
            let _work = relay
                .pending_slot(ip)
                .await
                .ok_or_else(|| BUSY.to_string())?;
            let r = match answer {
                AuthContinue::Totp { code } => {
                    relay
                        .accounts
                        .mfa_totp(ctx, &user, &pending.info, &code)
                        .await
                }
                AuthContinue::Recovery { code } => relay
                    .accounts
                    .mfa_recovery(ctx, &user, &pending.info, &code)
                    .await
                    .map(|(s, _)| s),
                _ => return Err(unexpected()),
            };
            match r {
                Ok(s) => return Ok(s),
                Err(l4f_accounts::service::Error::Invalid(_)) => continue,
                Err(e) => return Err(e.message().to_string()),
            }
        }
    }
    .await;
    // The half-made session waiting for the code goes now, not with the sweep.
    if r.is_err() {
        let _ = relay.accounts.logout(&pending.token).await;
    }
    r
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn finish<S: AsyncRead + AsyncWrite + Unpin>(
    relay: &Relay,
    stream: &mut S,
    buf: &mut BytesMut,
    name: &str,
    session: NewSession,
    registered: bool,
    answers: &mut u32,
    ip: IpAddr,
) -> Result<SignedIn, String> {
    let gone = || "Something went wrong. Please try again.".to_string();
    let work = || async { relay.pending_slot(ip).await.ok_or_else(|| BUSY.to_string()) };
    let (user, info, scopes, blobs) = {
        let _work = work().await?;
        let (user, info, scopes) = relay
            .accounts
            .session_from_token(&session.token, util::now())
            .await
            .map_err(|_| gone())?
            .ok_or_else(gone)?;
        let blobs = if registered {
            None
        } else {
            Some(relay.vault(user.id).await.map_err(|_| gone())?)
        };
        (user, info, scopes, blobs)
    };
    // A device key names its account itself; the name typed must be it.
    if !user.username.eq_ignore_ascii_case(name.trim()) {
        return Err("That device belongs to another account.".into());
    }
    if let Some(blobs) = blobs {
        step(stream, AuthStep::Vault { blobs }).await?;
    }
    let AuthContinue::Keys {
        identity_key,
        prekey_bundle,
        reset_identity,
    } = next(stream, buf, STEP_WAIT, answers).await?
    else {
        return Err(unexpected());
    };
    // Stored for good, so bounded here (the bundle is checked by the caller).
    if identity_key.is_empty() || identity_key.len() > 64 {
        return Err("malformed identity key".into());
    }
    let _work = work().await?;
    let known = relay.identity(user.id).await.map_err(|_| gone())?;
    match &known {
        Some(known) if *known == identity_key => {}
        Some(_) if !reset_identity => {
            return Err("This device's identity key is not your account's. Open your vault, or reset your identity in the account settings.".into());
        }
        // Replacing the identity every peer pinned takes the password (and
        // codes), not a remembered device's key: one stolen device must not
        // turn every contact's pin into a warning (1.0 audit H1-14).
        Some(_) if !relay.accounts.fresh(&info, util::now()) => {
            return Err("Sign in with your password to reset your identity.".into());
        }
        _ => {
            relay
                .set_identity(user.id, &identity_key)
                .await
                .map_err(|_| gone())?;
            if known.is_some() {
                // Boxed: the sign-in's future is every connection's while it waits
                Box::pin(relay.gk_identity_reset(&user.id.0)).await;
            }
        }
    }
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
        vault_proven: None,
        by_secret: false,
        device: None,
        auto: false,
    })
}
