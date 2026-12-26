//! Pairing's own state: a pairing in progress (`PairLink`), what the other device sends, and the
//! relay's side (the asks it allows, the waiting devices it holds).

use l4f_accounts::model::{AccountId, User};
use l4f_accounts::store::Store;
use tracing::info;

use super::super::relay::{GK_NS, PINS_NS, VAULT_NS};
use super::super::Relay;

use l4f_accounts::service::OAuth;
use tokio::sync::mpsc;
use voipc_relay_rate::RateLimiter;

// ── Pairing ───────────────────────────────────────────────────────────────

/// What the other device sends a device waiting for the vault's key.
pub enum PairEvent {
    Nonce(Vec<u8>),
    Wrapped(Vec<u8>),
    Declined,
}

/// A pairing in progress, from the waiting device's side.
pub struct PairLink {
    pub user: AccountId,
    pub to_new: mpsc::Sender<PairEvent>,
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
                // What others gave that key: they give the new one theirs at their next DM
                // (`log::append`). What it gave them stays, they read its old messages by it
                "DELETE FROM voipc_wraps WHERE recipient = $1",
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
    #[cfg(any(test, feature = "test-support"))]
    pub fn pairs_open(&self) -> usize {
        self.pairs.len()
    }

    /// Three asks, then one per ten minutes, per account.
    pub fn spend_pair_ask(&self, user: AccountId) -> bool {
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
    pub async fn pair_event(&self, user: AccountId, pair: u64, event: PairEvent) {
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
