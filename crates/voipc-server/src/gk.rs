//! The group key on this relay: the engine (`voipc-relay-gk`: the groups, their actors, their
//! tables, the client messages) under the name the relay has always used, and what it asks the
//! relay about a session (`Sessions`).

pub use voipc_relay_gk::*;

use crate::state::ServerState;
use voipc_protocol::types::UserId;

impl Sessions for ServerState {
    fn session(&self, sid: UserId) -> Option<SessionKeys> {
        self.sessions
            .get(&sid)
            .map(|s| (s.account_id(), s.identity_key.clone()))
    }

    async fn identity_now(&self, account: [u8; 16]) -> Option<Vec<u8>> {
        let relay = self.accounts.as_ref()?;
        relay
            .identity(l4f_accounts::model::AccountId(account))
            .await
            .ok()
            .flatten()
    }
}
