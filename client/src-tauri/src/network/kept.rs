//! What a connection keeps for the next connection of the same account to the same relay: put
//! when it ends (`keep_sessions`, `keep_pins_and_floors`), taken when that one starts
//! (`take_kept`). The browser's is kept.ts.

use super::*;

/// An account's sessions and what was read, for its next connection to this server. They stay
/// in memory, a week at most: a disconnect the person chose wipes them
/// (`commands::disconnect`). Called once the connection's tasks stopped (`teardown`).
pub(super) fn keep_sessions(
    state: &AppState,
    server: &str,
    link: Option<&crate::account::AccountLink>,
    proto: u32,
    signal: &std::sync::Mutex<SignalState>,
) {
    let Some(link) = link else {
        return;
    };
    if proto < LIVE_PATH_SINCE {
        return;
    }
    let now = voipc_crypto::time::now_millis();
    let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
    let SignalState {
        stores, channels, ..
    } = &mut *sig;
    let Some(stores) = stores.as_ref() else {
        return;
    };
    let kept = channels.live_keep_sessions(stores, now);
    let account = link.session().account_id();
    state
        .kept_sessions
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert((server.to_string(), account), kept);
}

/// An account's pins and group-key floors, for its next connection to this server, as
/// `keep_sessions` keeps its sessions.
pub(super) fn keep_pins_and_floors(state: &AppState, server: &str, connection: &ActiveConnection) {
    let Some(link) = &connection.account else {
        return;
    };
    if connection.tcp_tx.proto() < LIVE_PATH_SINCE {
        return;
    }
    let account = link.session().account_id();
    if let Some(pins) = link.session().keep_pins() {
        state
            .kept_pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((server.to_string(), account), pins);
    }
    if let Some(floors) = link.session().keep_gk() {
        state
            .kept_gk
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((server.to_string(), account), floors);
    }
}

/// What the last connection of this account to `address` kept, taken over by this one: its
/// sessions, pins and group-key floors.
pub(super) fn take_kept(
    state: &AppState,
    address: &str,
    link: &Arc<crate::account::AccountLink>,
    sig: &mut SignalState,
) {
    let key = (address.to_string(), link.session().account_id());
    let kept = state
        .kept_sessions
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&key);
    if let Some(kept) = kept {
        // The stores are made before the sign-in (`init_signal`): what that
        // connection read goes into them, with its sessions
        let SignalState {
            stores, channels, ..
        } = &mut *sig;
        match stores.as_mut() {
            Some(stores) => channels.live_adopt_kept(stores, kept),
            None => warn!("no Signal stores to take the kept sessions over"),
        }
    }
    let kept = state
        .kept_pins
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&key);
    let kept_gk = state
        .kept_gk
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&key);
    let mut session = link.session();
    if let Some(kept) = kept {
        session.adopt_pins(kept);
    }
    if let Some(kept) = kept_gk {
        session.adopt_gk(kept);
    }
    // No key job until what it checks against is here
    if !session.pins_in() {
        sig.channels.live_wait_for_pins();
    }
}
