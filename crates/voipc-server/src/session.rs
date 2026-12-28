use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use bytes::{Bytes, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, error, info, warn};

use voipc_crypto::group_key::wire::post_digest;
use voipc_protocol::codec::{
    decode_client_msg, encode_server_msg, try_decode_frame, APP_VERSION, MAX_RELAY_CIPHERTEXT,
    PROTOCOL_VERSION,
};
use voipc_protocol::messages::{
    AuthStep, ClientMessage, ServerMessage, FIRST_STRUCTURED_REFUSAL, REFUSED_VERSION,
};
use voipc_protocol::types::*;

use crate::accounts::modlog;
use crate::accounts::Powers;
use crate::state::ServerState;
use voipc_relay_control::{control_queue_in, send_msg, ControlTx};

/// Shared with the desktop importer (`voipc_protocol::names`).
pub(crate) use voipc_protocol::names::bad_name_char;

mod admin;
mod auth;
mod camera;
mod channel_admin;
mod dispatch;
mod e2e;
mod group_keys;
mod invites;
mod lookups;
mod membership;
mod relay;
mod self_state;
mod share;
mod wire;
pub(crate) use self::admin::{admin_error, ban_reason, banned_by, eject, force_disconnect};
use self::auth::authenticate;
pub(crate) use self::camera::{cleanup_and_notify_cameras, end_camera, end_cameras_in};
use self::channel_admin::{channel_error, start_channel_delete_timer};
pub(crate) use self::channel_admin::{channel_updated, evict};
use self::dispatch::{handle_message, Cx};
#[cfg(test)]
use self::e2e::MAX_KEM_KEY_BYTES;
#[cfg(test)]
use self::e2e::PREKEYS_LOW;
use self::e2e::{bundle_is_sane, MAX_PREKEYS};
#[cfg(test)]
pub(crate) use self::group_keys::post_taken;
#[cfg(test)]
use self::group_keys::{gk_budget, FLOOR_AHEAD_GAP, FLOOR_AHEAD_GROUPS};
use self::group_keys::{gk_volunteer_late, handle_gk, legacy_refused, post_to_keyed, room_refused};
use self::invites::text_held;
use self::membership::{
    broadcast_user_joined, broadcast_user_left, handle_join_channel, member_gone, resend_user_list,
    send_roster, user_list,
};
pub(crate) use self::membership::{
    broadcast_user_updated, send_channel_list, send_exits, send_marks, user_info_for,
    EXITS_EVERY_SECS, MARKS_EVERY_SECS,
};
use self::relay::{both_in_channel, relayable, MAX_TEXT_POST, POST_TOO_LARGE};
use self::self_state::may_change_state;
pub(crate) use self::share::{cleanup_and_notify_screen_shares, handle_stop_screen_share};
use self::wire::{legacy_protocol_version, refuse, refuse_version};
pub(crate) use self::wire::{read_frame, write_msg, NoFrame};
pub(crate) use crate::accounts::db::profile::{
    passes_for, speaks_for_the_server, KEPT_FOR_THE_SERVER,
};

/// Handle a single control connection carrying the native wire format.
///
/// `stream` is one end of an in-process duplex fed by the QUIC session
/// bridge (`web::run_session`). `peer_label` is only used for logging;
/// `peer_ip` is the client's address (bans); `media_tx` is where the relay
/// queues media for this client; `sid_tx` tells the bridge the session id
/// once authentication succeeded (dropped unresolved on failure).
pub async fn handle_connection<S>(
    mut stream: S,
    peer_label: String,
    peer_ip: IpAddr,
    media_tx: mpsc::Sender<Bytes>,
    sid_tx: oneshot::Sender<SessionId>,
    state: Arc<ServerState>,
    binding: Option<[u8; voipc_crypto::bind::BIND_LEN]>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let peer_addr = peer_label;

    debug!(peer = %peer_addr, "new connection");

    // --- Authentication phase (each step with its own timeout) ---
    let mut buf = BytesMut::with_capacity(4096);
    // The big steps boxed: their state would otherwise be held in every idle connection's task
    let auth_result = Box::pin(authenticate(
        &mut stream,
        &mut buf,
        &state,
        &peer_addr,
        peer_ip,
        media_tx,
        sid_tx,
        binding,
    ))
    .await;
    let Admitted {
        user_id,
        session_id,
        account,
        // Whatever ends this task, a panic included, takes the session out again
        cleanup,
    } = match auth_result {
        Ok(admitted) => admitted,
        Err(e) => {
            // A stranger can repeat this as fast as it can dial: debug only
            debug!(peer = %peer_addr, "authentication failed: {}", e);
            return;
        }
    };

    // One line a connect floods a big relay's log: counted for the minute's line instead
    debug!(user_id, session_id, "user authenticated");
    let signed_in = match state.sessions.get(&session_id) {
        Some(s) if s.account.is_some() => "account",
        _ => "guest",
    };
    state.limits.count("signed in", signed_in);

    // --- Split into reader/writer ---
    let (read_half, mut write_half) = tokio::io::split(stream);

    // Session vanished between authenticate() and here — nothing to serve
    let Some(close) = state.sessions.get(&session_id).map(|s| s.close.clone()) else {
        return;
    };

    // Writer task: receives serialized messages from a channel and writes them to the stream
    let (tx, mut rx) = control_queue_in(&state.control_room, close.clone());

    let writer_handle = tokio::spawn(async move {
        while let Some(data) = rx.recv().await {
            if let Err(e) = write_half.write_all(&data).await {
                error!("control write error: {}", e);
                break;
            }
        }
    });

    // Sent from here (not inside authenticate) so that a failed write
    // still flows through the cleanup below instead of leaking the
    // registered session and username. Both are queued before the sender is
    // stored in the session, so no other task's frame comes first (plan 1f.8).
    let _ = send_msg(
        &tx,
        &ServerMessage::Authenticated {
            user_id,
            session_id,
            accounts: state.accounts.as_ref().map(|r| r.info()),
            account,
            files: state.files.as_ref().map(|f| f.limits()),
            emotes: state.emotes.as_ref().map(|e| e.access(session_id)),
        },
    );
    let _ = send_msg(&tx, &state.gk.hello());

    // Store the sender in the session
    match state.sessions.get_mut(&session_id) {
        Some(mut session) => session.control_tx = tx.clone(),
        None => {
            writer_handle.abort();
            return;
        }
    }
    // Where its groups send it what they push, before it can follow any
    if state.gk.on {
        state.gk.on_connect(session_id, tx.clone());
    }

    // What the account may do was read before its last sign-in step, which can take a while:
    // looked at again now that a change made since finds this session
    Box::pin(crate::accounts::recheck(&state, session_id)).await;
    if state.is_closing(session_id) {
        cleanup.finish().await;
        drop(tx);
        flush_writer(writer_handle).await;
        return;
    }

    // Send channel list
    let channel_list = state.channel_list_for(session_id).await;
    send_channel_list(&tx, channel_list);
    crate::layout::send(&state, session_id).await;
    if let Some(emotes) = &state.emotes {
        let _ = send_msg(&tx, &emotes.list());
    }
    crate::layout::send_styles(&state, &tx).await;
    crate::accounts::profile::send_server_profile(&state, &tx).await;
    crate::accounts::mention_power_at_connect(&state, session_id, user_id, &tx).await;
    crate::accounts::chat_mods_at_connect(&state, &tx).await;
    crate::accounts::modlog::send_marks(&state, &tx).await;
    crate::restrict::at_connect(&state, session_id, user_id, &tx);

    // Auto-join General (channel 0)
    if let Err(e) = Box::pin(handle_join_channel(
        &state, user_id, session_id, 0, None, &tx,
    ))
    .await
    {
        error!("failed to auto-join General: {}", e);
    }

    // An account that holds the admin role is admin from its first message
    // on. The client learns that only from AdminStatus, as after a token
    // login; the others already read it in the roster.
    if state.is_admin(session_id) {
        let _ = send_msg(
            &tx,
            &ServerMessage::AdminStatus {
                user_id,
                is_admin: true,
            },
        );
    }

    // --- Message loop with keepalive ---
    let idle_timeout = Duration::from_secs(300); // 5 min idle disconnect
    let keepalive_interval = Duration::from_secs(60);
    let mut last_activity = Instant::now();
    let mut keepalive_timer = tokio::time::interval(keepalive_interval);
    keepalive_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Skip the immediate first tick
    keepalive_timer.tick().await;

    let mut read_half = read_half;
    'conn: loop {
        let got_data = tokio::select! {
            result = read_half.read_buf(&mut buf) => {
                match result {
                    Ok(0) => {
                        debug!(user_id, "client disconnected (EOF)");
                        break;
                    }
                    Ok(_) => {
                        last_activity = Instant::now();
                        true
                    }
                    Err(e) => {
                        error!(user_id, "control read error: {}", e);
                        break;
                    }
                }
            }
            _ = keepalive_timer.tick() => {
                if last_activity.elapsed() >= idle_timeout {
                    info!(user_id, "client idle timeout, disconnecting");
                    break;
                }
                // Send keepalive ping to client
                let timestamp = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                let ping = ServerMessage::Ping { timestamp };
                let _ = send_msg(&tx, &ping);
                debug!(user_id, "sent keepalive ping");
                Box::pin(gk_volunteer_late(&state, session_id, &tx)).await;
                false
            }
            _ = close.notified() => {
                info!(user_id, "connection closed by the relay");
                break;
            }
        };

        if !got_data {
            continue; // keepalive tick, no data to decode
        }

        // Process complete messages in the buffer (max 20 per read to prevent burst DoS)
        let mut msgs_this_read = 0u32;
        loop {
            if msgs_this_read >= 20 {
                // Yield to the async runtime before processing more
                tokio::task::yield_now().await;
                msgs_this_read = 0;
            }
            match try_decode_frame(&mut buf) {
                Ok(Some(payload)) => {
                    // Told to go: what was still in the buffer is not done any more
                    if state.is_closing(session_id) {
                        break 'conn;
                    }
                    msgs_this_read += 1;
                    // The global per-session budget is spent on the frame, not
                    // on what the frame turns out to contain. Charging only
                    // the ones that decode leaves a peer free to send framed
                    // garbage at line rate: it costs us a read and a postcard
                    // pass every time and costs them nothing.
                    let allowed = state.spend(session_id, |s| &mut s.global_rate);
                    if !allowed {
                        // debug, not warn: by construction this fires once per
                        // dropped message, so a peer over its budget would be
                        // writing our log for us at whatever rate it chose.
                        debug!(user_id, "global rate limit exceeded, dropping message");
                        continue;
                    }
                    match decode_client_msg(&payload) {
                        Ok(msg) => {
                            // Boxed: its 16 KB of state would otherwise sit in every
                            // idle connection's task, not only while a message runs
                            if let Err(e) =
                                Box::pin(handle_message(msg, &state, user_id, session_id, &tx))
                                    .await
                            {
                                error!(user_id, "error handling message: {}", e);
                            }
                        }
                        Err(e) => {
                            // Same reason: a malformed frame is now paid for,
                            // but a line of log per frame is not a price we
                            // let the sender set.
                            debug!(user_id, "failed to decode client message: {}", e);
                        }
                    }
                }
                Ok(None) => break, // need more data
                Err(e) => {
                    // The bad length prefix is never consumed: keep reading
                    // and the buffer grows without bound. Drop the client.
                    error!(user_id, "frame decode error, disconnecting: {}", e);
                    break 'conn;
                }
            }
        }
    }

    // --- Cleanup ---
    cleanup.finish().await;
    // Let the writer flush what is queued (a Disconnected reason, for one):
    // cleanup_session dropped the session's control_tx clone, ours goes here, so
    // the writer sees the channel close once the queue is empty.
    drop(tx);
    flush_writer(writer_handle).await;
}

/// Lets a connection's writer send what is queued, for two seconds at most.
async fn flush_writer(mut writer: tokio::task::JoinHandle<()>) {
    if tokio::time::timeout(Duration::from_secs(2), &mut writer)
        .await
        .is_err()
    {
        writer.abort();
    }
}

/// A listed session's way out again, held from the moment it is listed (a ghost would keep
/// its name, its seat and its roster entry until a restart). The connection task calls
/// `finish`; dropped before that, on a panic or when the task is cancelled from outside (a
/// relay shutting down, a handler aborted after its connection ended), it does the same.
struct CleanupGuard {
    state: Option<Arc<ServerState>>,
    user_id: UserId,
    session_id: SessionId,
    peer_ip: IpAddr,
}

impl CleanupGuard {
    fn new(state: &Arc<ServerState>, session: SessionId, user: UserId, peer_ip: IpAddr) -> Self {
        Self {
            state: Some(state.clone()),
            user_id: user,
            session_id: session,
            peer_ip,
        }
    }

    /// The session's normal end, done when this returns.
    async fn finish(mut self) {
        if let Some(cleanup) = self.start() {
            let _ = cleanup.await;
        }
    }

    /// `cleanup_session` in a task of its own: a connection aborted while it waits for the
    /// cleanup does not leave it half done.
    fn start(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        let state = self.state.take()?;
        let (user_id, session_id) = (self.user_id, self.session_id);
        // Its connection slot goes back to the pre pool here and not in that task: the
        // transport hands the slot back (`PreSlot`) as soon as the connection task is gone
        state.limits.demote(self.peer_ip);
        Some(tokio::spawn(async move {
            cleanup_session(&state, user_id, session_id).await;
        }))
    }
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        if self.state.is_some() {
            let (user_id, session_id) = (self.user_id, self.session_id);
            // Only a panic is an error: a shutdown cancels every connection's task, and
            // said one ERROR per client
            if std::thread::panicking() {
                error!(
                    user_id,
                    session_id, "connection task ended without cleaning up; cleaning up now"
                );
            } else {
                debug!(
                    user_id,
                    session_id, "connection task cancelled; cleaning up"
                );
            }
            self.start();
        }
    }
}

/// What a finished handshake hands the connection loop.
struct Admitted {
    user_id: UserId,
    session_id: SessionId,
    account: Option<AccountInfo>,
    cleanup: CleanupGuard,
}

/// Clean up when a user disconnects (`CleanupGuard`).
async fn cleanup_session(state: &Arc<ServerState>, user_id: UserId, session_id: SessionId) {
    // Clean up screen share state before leaving the channel
    let channel_id = state.sessions.get(&session_id).map_or(0, |s| s.channel_id);
    if channel_id != 0 {
        cleanup_and_notify_screen_shares(state, user_id, session_id, channel_id).await;
        cleanup_and_notify_cameras(state, user_id).await;
    }

    // Text subscriptions go first: they are not the channel the session names,
    // so nothing else would ever clear them. It tells nobody.
    for (text_channel_id, remaining) in state.leave_all_text_channels(user_id).await {
        if remaining == 0 {
            start_channel_delete_timer(state, text_channel_id).await;
        }
    }

    // Leave channel and notify ALL users
    if let Some((left_channel_id, remaining_count)) =
        state.leave_current_channel(user_id, session_id).await
    {
        broadcast_user_left(state, user_id, left_channel_id, Some(user_id)).await;

        // Start auto-delete timer if channel is now empty and not General
        if remaining_count == 0 && left_channel_id != 0 {
            start_channel_delete_timer(state, left_channel_id).await;
        }
    }

    // Its file tickets, uploads and waits: the slot of an upload it held
    // passes to the next member with the same file
    crate::files::session_ended(state, session_id).await;
    if let Some(emotes) = &state.emotes {
        emotes.forget(session_id);
    }

    let removed = state.remove_session(session_id).await;
    // The account's l4f session ends with the connection: rows for every
    // reconnect would otherwise wait for the sweep.
    if let (Some(relay), Some(account)) = (state.accounts.clone(), removed.and_then(|s| s.account))
    {
        if let Err(e) = relay.accounts.logout(&account.token).await {
            warn!(user_id, "ending the account session: {e}");
        }
    }
    debug!(user_id, session_id, "session cleaned up");
}

/// Broadcast a message to ALL connected users, optionally excluding one.
///
/// Serialized once rather than once per recipient: this is the widest fan-out
/// the server has — every join, leave and channel change goes through it — and
/// it runs while holding a shard of the session map.
pub(crate) async fn broadcast_to_all(
    state: &ServerState,
    msg: &ServerMessage,
    exclude_user: Option<UserId>,
) {
    let Ok(data) = encode_server_msg(msg).map(bytes::Bytes::from) else {
        return;
    };
    for entry in state.sessions.iter() {
        let session = entry.value();
        if Some(session.user_id) == exclude_user {
            continue;
        }
        let _ = session.control_tx.try_send(data.clone());
    }
}

/// Broadcast a message to all members of a channel, optionally excluding one user.
async fn broadcast_to_channel(
    state: &ServerState,
    channel_id: ChannelId,
    msg: &ServerMessage,
    exclude_user: Option<UserId>,
) {
    // Collect the recipients under the channels read lock, send after
    // releasing it — the same shape, and for the same reason, as the voice
    // fan-out in `media.rs`. The lock is write-preferring, so a queued join or
    // leave stalls every reader behind it, and holding it across a loop that
    // serializes the message once per recipient puts that stall in the path of
    // every voice packet on the server.
    let member_txs: Vec<ControlTx> = if channel_id == 0 {
        // The lobby's switches go to its watchers while it is small; rows carry them
        crate::lobby::hearers(state)
            .await
            .into_iter()
            .filter(|&uid| Some(uid) != exclude_user)
            .filter_map(|uid| Some(state.sessions.get(&uid)?.control_tx.clone()))
            .collect()
    } else {
        let channels = state.channels.read().await;
        let Some(channel) = channels.get(&channel_id) else {
            return;
        };
        channel
            .members
            .iter()
            .filter(|&&uid| Some(uid) != exclude_user)
            .filter_map(|uid| Some(state.sessions.get(uid)?.control_tx.clone()))
            .collect()
    };
    let Ok(data) = encode_server_msg(msg)
        .map(bytes::Bytes::from)
        .inspect_err(|e| warn!("refusing to broadcast a message that cannot be framed: {e}"))
    else {
        return;
    };
    for tx in member_txs {
        let _ = tx.try_send(data.clone());
    }
}

/// Send a server message to a client's control stream.
///
/// Never awaits: callers hold DashMap shard guards (broadcasts iterate
/// `sessions`), so a client that stops reading its socket must not be able
/// to park the whole server behind its full queue. A client that cannot
/// drain 256 control messages is dead anyway.
#[cfg(test)]
mod tests;

#[cfg(test)]
mod idle_task_size {
    /// Every connection's handler task holds this future while the connection is idle: the
    /// big steps it awaits are boxed, or 100,000 connections hold 2 GB of it (was 19.9 KB).
    #[test]
    fn an_idle_connections_task_stays_small() {
        let state = std::sync::Arc::new(crate::state::test_support::make_state());
        let (end, _other) = tokio::io::duplex(64);
        let (media_tx, _media_rx) = tokio::sync::mpsc::channel(1);
        let (sid_tx, _sid_rx) = tokio::sync::oneshot::channel();
        let ip = "127.0.0.1".parse().unwrap();
        let task = super::handle_connection(end, String::new(), ip, media_tx, sid_tx, state, None);
        let size = std::mem::size_of_val(&task);
        assert!(size < 4096, "the handler's future grew to {size} bytes");
    }
}
