//! Pairing: a new device that signed in through a provider gets the vault's key from one of the
//! account's other devices, when the codes on both match.

use super::*;

/// A person walking to their other device.
const PAIR_WAIT: Duration = Duration::from_secs(120);

// ── Pairing ───────────────────────────────────────────────────────────────

/// What the other device sends a device waiting for the vault's key.
pub enum PairEvent {
    Nonce(Vec<u8>),
    Wrapped(Vec<u8>),
    Declined,
}

/// A pairing in progress, from the waiting device's side.
pub struct PairLink {
    user: AccountId,
    to_new: mpsc::Sender<PairEvent>,
}

/// The other device's next word, within `PAIR_WAIT`, listening to this device all
/// the while: it sends nothing here, so a frame or a hang-up ends the pairing, and
/// `pair` tells the other device at once. `read_frame` keeps its bytes in `buf`, so
/// dropping it loses nothing.
async fn pair_wait<S: AsyncRead + Unpin>(
    events: &mut mpsc::Receiver<PairEvent>,
    stream: &mut S,
    buf: &mut BytesMut,
) -> Result<Option<PairEvent>, String> {
    tokio::select! {
        event = tokio::time::timeout(PAIR_WAIT, events.recv()) => Ok(event.ok().flatten()),
        _ = crate::session::read_frame(stream, buf, PAIR_WAIT + Duration::from_secs(1)) => {
            Err("connection closed during sign-in".into())
        }
    }
}

/// Runs one pairing. `Ok` both when the key arrived and when the other device
/// said no (`PairRefused`): what opens the account is the person's choice again.
pub(super) async fn pair<S: AsyncRead + AsyncWrite + Unpin>(
    state: &ServerState,
    relay: &Relay,
    stream: &mut S,
    buf: &mut BytesMut,
    user: AccountId,
    commitment: Vec<u8>,
    answers: &mut u32,
) -> Result<(), String> {
    if commitment.len() != 32 {
        return Err(unexpected());
    }
    // Each ask puts a question on the person's other device: a stranger holding
    // their provider account must not be able to wear them down.
    if !relay.spend_pair_ask(user) {
        return refuse_pair(stream, PAIR_TOO_MANY).await;
    }
    // From here the ask has its limit above, so a refusal gives back what it used of the
    // connection's answers: asks that time out must not leave too few for the one that
    // goes through.
    let before = *answers - 1;
    let other = state.account_sessions.get(&user.0).map(|s| *s);
    let Some(tx) = other.and_then(|id| state.sessions.get(&id).map(|s| s.control_tx.clone()))
    else {
        *answers = before;
        return refuse_pair(stream, PAIR_NOBODY_ONLINE).await;
    };
    // In 32 bits: the apps' front ends hold it as a JS number
    let pair = u64::from(rand::random::<u32>());
    let (to_new, mut events) = mpsc::channel(4);
    let told = |reply: AccountReply| {
        voipc_relay_control::send_msg(&tx, &ServerMessage::Account(reply)).map_err(|_| ())
    };
    // One at a time on the other device, which declines what comes behind an open ask.
    // An ask still open here is from a device that died with no hang-up yet, or that
    // this person gave up on: the new one takes over, and the old one hears it first.
    let open: Vec<u64> = relay
        .pairs
        .iter()
        .filter(|p| p.user == user)
        .map(|p| *p.key())
        .collect();
    for ended in open {
        relay.pairs.remove(&ended);
        let _ = told(AccountReply::PairEnded { pair: ended });
    }
    relay.pairs.insert(pair, PairLink { user, to_new });
    // `Some`: why the ask was refused
    let r = async {
        if told(AccountReply::PairAsked { pair, commitment }).is_err() {
            return Ok(Some(PAIR_NO_ANSWER));
        }
        let nonce = match pair_wait(&mut events, stream, buf).await? {
            Some(PairEvent::Nonce(nonce)) => nonce,
            Some(PairEvent::Declined) => return Ok(Some(PAIR_SAID_NO)),
            _ => return Ok(Some(PAIR_NO_ANSWER)),
        };
        step(stream, AuthStep::PairNonce { nonce }).await?;
        let AuthContinue::PairReveal { ephemeral, blind } =
            next(stream, buf, STEP_WAIT, answers).await?
        else {
            return Err(unexpected());
        };
        if told(AccountReply::PairRevealed {
            pair,
            ephemeral,
            blind,
        })
        .is_err()
        {
            return Ok(Some(PAIR_NO_ANSWER));
        }
        match pair_wait(&mut events, stream, buf).await? {
            Some(PairEvent::Wrapped(wrapped)) => {
                step(stream, AuthStep::PairWrapped { wrapped }).await?;
                Ok(None)
            }
            Some(PairEvent::Declined) => Ok(Some(PAIR_SAID_NO)),
            _ => Ok(Some(PAIR_TOO_LATE)),
        }
    }
    .await;
    relay.pairs.remove(&pair);
    let _ = told(AccountReply::PairEnded { pair });
    match r? {
        Some(reason) => {
            *answers = before;
            refuse_pair(stream, reason).await
        }
        None => Ok(()),
    }
}

async fn refuse_pair<S: AsyncWrite + Unpin>(stream: &mut S, reason: &str) -> Result<(), String> {
    step(
        stream,
        AuthStep::PairRefused {
            reason: reason.into(),
        },
    )
    .await
}

impl Relay {
    /// `voipc-server admin reclaim`: an account back to unopened, for someone who
    /// lost every device and the recovery key. Only without a password: with one,
    /// a sign-in or a reset is the way back, and this would lock it out instead.
    pub async fn reclaim(
        &self,
        ctx: &l4f_accounts::service::Ctx,
        user: &User,
    ) -> Result<(), String> {
        let failed = |e: sqlx::Error| e.to_string();
        if user.has_password {
            return Err(format!(
                "{} has a password: it signs in with that, or resets it with the recovery key.",
                user.username
            ));
        }
        self.power_back_to_waiting(user.id)
            .await
            .map_err(|e| e.to_string())?;
        self.accounts
            .reset_2fa_as_host(ctx, user.id)
            .await
            .map_err(|e| e.message().to_string())?;
        for ns in [VAULT_NS, PINS_NS, GK_NS] {
            self.store()
                .delete_blobs(user.id, ns)
                .await
                .map_err(failed)?;
        }
        let id = &user.id.0[..];
        db!(self.store(), pool => {
            // Its log key went with the vault: nobody can wrap to it any more, and
            // a member nobody can reach would hold up every writer in the channel.
            for q in [
                "DELETE FROM voipc_identity WHERE account = $1",
                "DELETE FROM voipc_logkeys WHERE account = $1",
                "DELETE FROM voipc_log_kems WHERE account = $1",
                "DELETE FROM voipc_members WHERE account = $1",
                "DELETE FROM voipc_pending WHERE owner = $1 OR recipient = $1",
            ] {
                sqlx::query(q).bind(id).execute(pool).await.map_err(failed)?;
            }
        });
        // Whoever held the old key is out at each writer's next post, the same as a leaver
        super::super::log::walk(self.store(), &user.id.0)
            .await
            .map_err(|e| e.to_string())?;
        // Its seat keys and what they made go too; its seats exit at the claim that opens it
        // anew, in the relay's own process
        self.gk_identity_reset(&user.id.0).await;
        info!(user = %user.id.hex(), "account reclaimed from the shell");
        Ok(())
    }

    /// Pairings in progress.
    #[cfg(test)]
    pub(crate) fn pairs_open(&self) -> usize {
        self.pairs.len()
    }

    /// Three asks, then one per ten minutes, per account.
    pub(crate) fn spend_pair_ask(&self, user: AccountId) -> bool {
        self.pair_asks
            .entry(user)
            .or_insert_with(|| RateLimiter::new(3.0, 1.0 / 600.0))
            .try_consume()
    }

    /// A provider's application, for a relay that has a web address.
    pub fn with_providers(mut self, oauth: OAuth) -> Relay {
        self.accounts = self.accounts.with_oauth(oauth);
        self
    }

    /// Passes a device's answer on, if the pairing is this account's.
    pub(in super::super) async fn pair_event(&self, user: AccountId, pair: u64, event: PairEvent) {
        let to_new = self
            .pairs
            .get(&pair)
            .filter(|p| p.user == user)
            .map(|p| p.to_new.clone());
        if let Some(to_new) = to_new {
            let _ = to_new.send(event).await;
        }
    }
}
