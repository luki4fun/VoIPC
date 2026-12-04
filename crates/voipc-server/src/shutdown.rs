//! The relay's stop: the signal it waits for, then the clients told, what is queued written,
//! and the restart into an update when an update was the reason.

use std::time::Duration;

use tracing::info;
use voipc_protocol::messages::ServerMessage;

use crate::state::ServerState;
use crate::update;

/// SIGINT (Ctrl+C) or SIGTERM (`docker stop`, systemd): either one tells
/// the clients the server is going down instead of being killed mid-call
pub(super) async fn signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            },
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

/// The stop, once the listener has stopped taking connections: `updating_to` is the version
/// to restart into, when an update stopped it.
pub(super) async fn finish(
    state: &ServerState,
    updating_to: Option<String>,
    update_paths: Option<&update::Paths>,
) {
    // Graceful shutdown: notify all connected clients
    info!("broadcasting shutdown to all connected clients");
    let shutdown_msg = ServerMessage::ServerShutdown {
        reason: match &updating_to {
            Some(v) => format!("updating to VoIPC {v}"),
            None => "server shutting down".into(),
        },
    };
    if let Ok(data) = voipc_protocol::codec::encode_server_msg(&shutdown_msg) {
        state.broadcast_raw_to_all(&data).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    // The emote list's last changes, written now rather than a moment later
    if let Some(store) = &state.emotes {
        store.flush().await;
    }
    // What the group keys' actors had queued (an exit, a removal proposed, an eager seat),
    // handled and written before the pool closes or the process ends (dive 4 F7)
    state.gk.drain(Duration::from_secs(3)).await;
    if let (Some(version), Some(paths)) = (updating_to, update_paths) {
        // Its locks go with the pool, not with the exec
        if let Some(relay) = &state.accounts {
            relay.store().close().await;
        }
        info!(%version, "restarting into the update");
        update::restart(paths, &version);
    }
    info!("server shut down");
}
