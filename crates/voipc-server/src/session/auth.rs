//! Signing a connection in: version and capacity, the account or guest it is, the rules a
//! name must follow, bans, and taking over an older session of the same account.

use super::*;

/// Perform the authentication handshake: one `Authenticate` for a guest, and
/// for an account the steps in `accounts::sign_in` after it.
#[allow(clippy::too_many_arguments)]
pub(super) async fn authenticate<S>(
    stream: &mut S,
    buf: &mut BytesMut,
    state: &Arc<ServerState>,
    peer_addr: &str,
    peer_ip: IpAddr,
    media_tx: mpsc::Sender<Bytes>,
    sid_tx: oneshot::Sender<SessionId>,
    binding: Option<[u8; voipc_crypto::bind::BIND_LEN]>,
) -> Result<Admitted>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let Hello {
        username,
        app_version,
        auto,
        identity_key,
        prekey_bundle,
        account,
    } = hello(stream, buf).await?;

    let relay = state.accounts.clone();
    // An account is asked once we know whose it is: a full relay lets in who can put
    // somebody out, and who only comes back to the seat they have
    if (account.is_none() || relay.is_none()) && !seat_for(state, &Seat::Guest) {
        refuse(stream, "server is full").await?;
        anyhow::bail!("server full");
    }

    let signed_in = match (&relay, account) {
        (None, Some(_)) => {
            refuse(stream, "this server has no accounts").await?;
            anyhow::bail!("account sign-in on a server without accounts");
        }
        (Some(relay), Some(start)) => {
            // Permits are taken inside, around the relay's own work only
            match crate::accounts::sign_in(
                state,
                relay,
                stream,
                buf,
                &username,
                start,
                peer_ip,
                &app_version,
                auto,
                binding,
            )
            .await
            {
                Ok(s) => Some(s),
                Err(reason) => {
                    refuse(stream, &reason).await?;
                    anyhow::bail!("account sign-in refused: {reason}");
                }
            }
        }
        (Some(relay), None) if relay.required => {
            write_msg(
                stream,
                &ServerMessage::AuthStep(AuthStep::AccountRequired {
                    registration: relay.info().registration,
                }),
            )
            .await?;
            anyhow::bail!("guest on a server that requires accounts");
        }
        _ => None,
    };

    // An account's name is the account's (l4f checked it); a guest's is
    // checked here.
    let (username, identity_key, prekey_bundle) = match &signed_in {
        Some(s) => (
            s.user.username.clone(),
            Some(s.identity_key.clone()),
            Some(s.prekey_bundle.clone()),
        ),
        None => (username.trim().to_string(), identity_key, prekey_bundle),
    };
    // A name may carry a "#1234" tag (the client adds one) so that two people
    // can go by the same name; only the name counts against the limit.
    // Uniqueness is on the whole. Without accounts the tag is optional, so
    // tools and tests can log in bare; with them a guest needs one, and the
    // name part must not be an account's.
    let tagged = username
        .rsplit_once('#')
        .filter(|(_, tag)| tag.len() == 4 && tag.bytes().all(|b| b.is_ascii_digit()));
    name_rules(stream, &relay, &signed_in, &username, tagged).await?;

    turned_away(stream, state, peer_ip, &signed_in, &prekey_bundle).await?;

    let user_id = state.next_user_id();
    // Deliberately the same value: the client keys per-user
    // volume and speaking state by the session_id in voice
    // packets, but its UI only knows user_ids.
    let session_id = user_id;

    // A guest a moderator took off posts does not get to say it in a name instead, as an
    // account is refused a display name. Not for the wait: that would rename any waiting
    // guest who reloads, and stop no first visit.
    let username = if signed_in.is_none() && crate::restrict::guest_text_held(state, peer_ip) {
        tagged.map_or_else(|| "guest".to_string(), |(_, tag)| format!("guest#{tag}"))
    } else {
        username
    };
    let username_lower = username.to_lowercase();
    let account_id = signed_in.as_ref().map(|s| s.user.id.0);
    // Someone the move knows has their own start for the wait. Only read where there is a
    // wait, and a failed read refuses the sign-in: counting from `created_at` would be the
    // wrong answer without saying so. Read before the name is taken: from there to the session's
    // `CleanupGuard` nothing waits, or a connection that ends there would leave its name held.
    let wait_mins = i64::from(state.settings.new_member_wait_mins);
    let wait_from = match (&signed_in, &state.accounts) {
        (Some(s), Some(relay)) if wait_mins > 0 => relay.wait_from(s.user.id, wait_mins * 60).await,
        _ => Ok(None),
    };
    if let Err(e) = &wait_from {
        warn!("reading when an account's wait starts: {e:#}");
    }
    let wait_unread = wait_from.is_err();
    let returns = take_name(stream, state, &signed_in, &username_lower, session_id).await?;
    let seat = match &signed_in {
        None => Seat::Guest,
        Some(s) if returns || holds_role(s) => Seat::Kept,
        Some(_) => Seat::Account,
    };

    // Create a placeholder sender (will be replaced after split)
    let placeholder_tx = ControlTx::placeholder();

    let mut session = crate::state::UserSession::new(
        user_id,
        username.clone(),
        placeholder_tx,
        media_tx,
        peer_ip,
        state.max_users,
        state
            .channel_budget
            .load(std::sync::atomic::Ordering::Relaxed),
    );
    // What this particular client brought with it; the budgets
    // and the rest are the same for everybody (state.rs).
    session.identity_key = identity_key;
    // The tunnel's label (`tunnel::run`): such a client watches shares from here, never
    // from an edge
    session.tunnel = peer_addr.starts_with("tcp:");
    session.bundle = prekey_bundle.map(|mut b| {
        b.prekeys.truncate(MAX_PREKEYS);
        b
    });
    let account = signed_in.map(|s| {
        session.account = Some(crate::state::AccountSession {
            user: s.user.clone(),
            token: s.token,
            info: s.info,
            scopes: Vec::new(),
            needs_2fa: s.account.needs_2fa,
            device_challenge: None,
            wait_from: wait_from.ok().flatten(),
            standing: s.standing,
            step_up_at: None,
            vault_proven: s.vault_proven,
            binding,
            key_challenge: None,
            key_stepped: None,
            by_secret: s.by_secret,
            device: s.device,
        });
        session.set_scopes(s.user, s.scopes);
        s.account
    });

    let refused = if state.sessions.contains_key(&session_id) {
        // An id that is already taken means the counter wrapped
        // and came back round to a session that is still live.
        // Inserting over it would drop that connection's writer on
        // the floor and leave its loop serving somebody else's
        // state, so refuse the new connection instead: the one
        // arriving can be told to try again, the one already here
        // cannot be told anything.
        Some("session id already in use, please reconnect")
    } else if wait_unread {
        Some("Something went wrong. Please try again.")
    } else if !seat_for(state, &seat) {
        Some("server is full")
    } else {
        // Out of the pre-authentication pool, which page loads and handshakes
        // share, into the one signed-in sessions use (main.rs `ConnLimits`). The
        // server may have filled up while an account signed in (1.0 audit H1-18).
        state.limits.promote(peer_ip).err()
    };
    if let Some(reason) = refused {
        state
            .username_to_session
            .remove_if(&username_lower, |_, sid| *sid == session_id);
        if let Some(a) = &session.account {
            state
                .account_sessions
                .remove_if(&a.user.id.0, |_, sid| *sid == session_id);
        }
        end_unused_sign_in(state, session.account.as_ref().map(|a| a.token.as_str())).await;
        refuse(stream, reason).await?;
        anyhow::bail!("{reason} (session {session_id})");
    }
    state.sessions.insert(session_id, session);
    let cleanup = CleanupGuard::new(state, session_id, user_id, peer_ip);
    settle(state, session_id, account_id, peer_ip).await;
    // The bridge can start routing this session's media now
    let _ = sid_tx.send(session_id);

    debug!(
        peer = %peer_addr,
        username = %username,
        user_id,
        session_id,
        account = account.is_some(),
        "authenticated"
    );

    Ok(Admitted {
        user_id,
        session_id,
        account,
        cleanup,
    })
}

/// Who asks for a seat (`seat_for`).
enum Seat {
    Guest,
    Account,
    /// Someone with privileges, who must get in to put others out, or an account that takes
    /// the place of its own older session. `ConnLimits` still bounds them.
    Kept,
}

/// Whether there is a seat. A relay with accounts keeps a sixteenth of `max_users` for them
/// (at least one, at most 100): guests cost nothing to make, and from two addresses they took
/// every seat of a default relay.
fn seat_for(state: &ServerState, who: &Seat) -> bool {
    let max = state.max_users as usize;
    let room = match who {
        Seat::Kept => return true,
        Seat::Guest if state.accounts.is_some() => max - (max / 16).clamp(1, 100).min(max / 2),
        Seat::Guest | Seat::Account => max,
    };
    state.user_count() < room
}

/// Whether the account signing in holds a group with privileges, also one whose privileges
/// wait for two-factor codes.
fn holds_role(s: &crate::accounts::SignedIn) -> bool {
    s.account.needs_2fa || crate::accounts::holds_power(&s.scopes)
}

/// What the first frame says: an `Authenticate` in our protocol.
struct Hello {
    username: String,
    app_version: String,
    /// The app came back by itself (`voipc_crypto::account::sign_in_version`).
    auto: bool,
    identity_key: Option<Vec<u8>>,
    prekey_bundle: Option<PreKeyBundleData>,
    account: Option<AccountStart>,
}

/// The first frame, which must be an `Authenticate` in our protocol; a client that speaks another
/// is told which one this relay speaks.
async fn hello<S>(stream: &mut S, buf: &mut BytesMut) -> Result<Hello>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    // The first frame within 5 s; an account's later steps keep their own
    // clocks (a person typing a code gets two minutes).
    let payload = match read_frame(stream, buf, Duration::from_secs(5)).await {
        Ok(payload) => payload,
        Err(NoFrame::TimedOut) => anyhow::bail!("authentication timed out"),
        Err(NoFrame::Malformed) => anyhow::bail!("malformed frame during authentication"),
        Err(NoFrame::Closed) => anyhow::bail!("client disconnected during authentication"),
    };

    let msg = match decode_client_msg(&payload) {
        Ok(msg) => msg,
        Err(e) => {
            if let Some(v) = legacy_protocol_version(&payload).filter(|v| *v != PROTOCOL_VERSION) {
                refuse_version(stream, v).await?;
                anyhow::bail!("protocol version mismatch");
            }
            return Err(e.into());
        }
    };
    let ClientMessage::Authenticate {
        username,
        protocol_version,
        app_version,
        identity_key,
        prekey_bundle,
        account,
    } = msg
    else {
        anyhow::bail!("expected Authenticate message, got unexpected message type");
    };

    // A relay admits only its own protocol (1.0); any app version that speaks
    // it is in, and since 1.6 a newer app comes back speaking this one
    // (voipc_protocol::compat). `app_version` still names the client to l4f.
    if protocol_version != PROTOCOL_VERSION {
        refuse_version(stream, protocol_version).await?;
        anyhow::bail!("protocol version mismatch");
    }
    let (app_version, auto) = voipc_crypto::account::auto_mark_off(&app_version);
    Ok(Hello {
        username,
        app_version: app_version.to_string(),
        auto,
        identity_key,
        prekey_bundle,
        account,
    })
}

/// The rules a name must follow: its length and its characters, and for a guest on a relay with
/// accounts a #tag, and no name an account has or looks like.
async fn name_rules<S>(
    stream: &mut S,
    relay: &Option<Arc<crate::accounts::Relay>>,
    signed_in: &Option<crate::accounts::SignedIn>,
    username: &str,
    tagged: Option<(&str, &str)>,
) -> Result<()>
where
    S: AsyncWrite + Unpin,
{
    let name = tagged.map_or(username, |(name, _)| name);
    if name.trim().is_empty() || name.chars().count() > 32 {
        refuse(stream, "username must be 1-32 characters").await?;
        anyhow::bail!("invalid username");
    }

    if username.chars().any(bad_name_char) {
        refuse(stream, "username contains invalid characters").await?;
        anyhow::bail!("invalid username characters");
    }

    if let (Some(relay), None) = (&relay, &signed_in) {
        if tagged.is_none() {
            refuse(stream, "a guest's name needs a #tag on this server").await?;
            anyhow::bail!("untagged guest name");
        }
        // Account names are ASCII (`normalize_username`), so a guest's in
        // another script can only pass for one: a Cyrillic `а` for `a`. The
        // name its look-alikes spell is checked like the name itself (S-014).
        let looks = passes_for(name);
        if looks
            .iter()
            .any(|look| crate::accounts::placeholder::kept_for_the_move(look))
        {
            refuse(stream, crate::accounts::placeholder::KEPT_FOR_THE_MOVE).await?;
            anyhow::bail!("guest took the move's name shape");
        }
        if looks.iter().any(|look| speaks_for_the_server(look)) {
            refuse(stream, KEPT_FOR_THE_SERVER).await?;
            anyhow::bail!("guest took a name of the server's staff");
        }
        for look in &looks {
            if !look.eq_ignore_ascii_case(name) && is_account_name(stream, relay, look).await? {
                refuse(stream, "that name looks like an account's on this server").await?;
                anyhow::bail!("guest name looks like an account's");
            }
        }
        if is_account_name(stream, relay, name).await? {
            refuse(
                stream,
                "that name belongs to an account here — sign in, or pick another",
            )
            .await?;
            anyhow::bail!("guest took an account's name");
        }
    }
    Ok(())
}

/// Whether an account has this name. A database that does not answer is said to whoever asked in.
async fn is_account_name<S>(
    stream: &mut S,
    relay: &crate::accounts::Relay,
    name: &str,
) -> Result<bool>
where
    S: AsyncWrite + Unpin,
{
    match relay.is_account_name(name).await {
        Ok(is) => Ok(is),
        Err(e) => {
            refuse(stream, "the server has a problem, try again in a minute").await?;
            Err(e)
        }
    }
}

/// Who is turned away at the door: a banned account or address, and a malformed pre-key bundle.
async fn turned_away<S>(
    stream: &mut S,
    state: &Arc<ServerState>,
    peer_ip: IpAddr,
    signed_in: &Option<crate::accounts::SignedIn>,
    prekey_bundle: &Option<PreKeyBundleData>,
) -> Result<()>
where
    S: AsyncWrite + Unpin,
{
    // An account's ban, then the address's; someone holding a role here gets
    // past an address ban (1.0 audit H1-07)
    if let Some(why) = crate::bans::refusal(
        state,
        peer_ip,
        signed_in.as_ref().map(|s| (s.user.id.0, holds_role(s))),
    ) {
        end_unused_sign_in(state, signed_in.as_ref().map(|s| s.token.as_str())).await;
        refuse(stream, &why).await?;
        anyhow::bail!("banned");
    }

    if prekey_bundle.as_ref().is_some_and(|b| !bundle_is_sane(b)) {
        end_unused_sign_in(state, signed_in.as_ref().map(|s| s.token.as_str())).await;
        refuse(stream, "pre-key bundle is malformed").await?;
        anyhow::bail!("oversized pre-key bundle");
    }
    Ok(())
}

/// The name this session takes: an account signing in again takes it over from its older
/// session; a guest's is reserved, or refused when taken. True when it took the place of a
/// session that was still there.
async fn take_name<S>(
    stream: &mut S,
    state: &Arc<ServerState>,
    signed_in: &Option<crate::accounts::SignedIn>,
    username_lower: &str,
    session_id: SessionId,
) -> Result<bool>
where
    S: AsyncWrite + Unpin,
{
    let mut returns = false;
    match &signed_in {
        // An account signing in again takes over: the name and the account
        // move to this connection, and the old one is told why it closes.
        // An app that came back by itself does so only from its own device: of two that come
        // back at once, the second finds the account taken here.
        Some(s) => {
            let id = s.user.id.0;
            let free = match state.account_sessions.entry(id) {
                dashmap::mapref::entry::Entry::Occupied(_) => false,
                dashmap::mapref::entry::Entry::Vacant(entry) => {
                    entry.insert(session_id);
                    true
                }
            };
            let elsewhere = |d: &Vec<u8>| crate::accounts::in_use_elsewhere(state, &id, d);
            if !free && s.auto && s.device.as_ref().is_some_and(elsewhere) {
                end_unused_sign_in(state, Some(s.token.as_str())).await;
                refuse(stream, crate::accounts::IN_USE_ELSEWHERE).await?;
                anyhow::bail!("signed in on another device");
            }
            state
                .username_to_session
                .insert(username_lower.to_string(), session_id);
            // Not again where it was free: whoever took it over since then has it
            if !free {
                if let Some(old) = state.account_sessions.insert(id, session_id) {
                    returns = state.sessions.contains_key(&old);
                    force_disconnect(state, old, "signed in on another device").await;
                }
            }
        }
        // Atomic username reservation — prevents race between two
        // simultaneous registrations with the same name
        None => match state.username_to_session.entry(username_lower.to_string()) {
            dashmap::mapref::entry::Entry::Occupied(_) => {
                refuse(stream, "username already taken").await?;
                anyhow::bail!("username taken");
            }
            dashmap::mapref::entry::Entry::Vacant(entry) => {
                entry.insert(session_id);
            }
        },
    }
    Ok(returns)
}

/// What may have changed while this sign-in was under way, once its session is listed: a second
/// sign-in of the same account that finished with it, a ban that landed; then its restrictions
/// and its gates.
async fn settle(
    state: &Arc<ServerState>,
    session_id: SessionId,
    account_id: Option<[u8; 16]>,
    peer_ip: IpAddr,
) {
    // Two sign-ins of one account that finish together: the takeover above
    // ran before either was listed, so the later one found nothing to close.
    // Whichever does not hold the account now steps aside (1.0 audit H1-10).
    if let Some(id) = account_id {
        if state
            .account_sessions
            .get(&id)
            .is_some_and(|sid| *sid != session_id)
        {
            force_disconnect(state, session_id, "signed in on another device").await;
        }
    }
    // A ban that landed while this sign-in was under way found no session to
    // end (`bans::enforce`): look again now that this one is listed (S-019)
    let held = state
        .sessions
        .get(&session_id)
        .and_then(|s| s.account.as_ref().map(|a| (a.user.id.0, s.holds_role())));
    if let Some(why) = crate::bans::refusal(state, peer_ip, held) {
        force_disconnect(state, session_id, &why).await;
    }
    crate::restrict::admit(state, session_id);
    crate::gates::prune_own(state, session_id).await;
}

/// An account session this connection will not use after all: ended now,
/// rather than by the idle sweep weeks later.
pub(super) async fn end_unused_sign_in(state: &ServerState, token: Option<&str>) {
    if let (Some(relay), Some(token)) = (state.accounts.as_ref(), token) {
        let _ = relay.accounts.logout(token).await;
    }
}
