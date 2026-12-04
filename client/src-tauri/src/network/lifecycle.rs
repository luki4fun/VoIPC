//! How a connection ends: torn down on a disconnect or a loss, every one of them at a quit, and
//! what it keeps for the next connection of the same account.

use super::*;

/// Close one connection for good: its microphone and screen capture, the
/// server's view of us, every task, and QUIC.
///
/// Called with the entry already out of `AppState::connections`, never under
/// that lock: this awaits the capture tasks, sleeps and closes QUIC for up to
/// half a second, and PTT and every other server would wait behind it.
pub async fn teardown(
    state: &AppState,
    app: &tauri::AppHandle,
    server: &str,
    mut connection: ActiveConnection,
) {
    connection.is_voice.store(false, Ordering::Relaxed);
    if clear_voice(state, server) {
        release_holds(app);
    }
    tell_undelivered(app, server, &connection);
    keep_pins_and_floors(state, server, &connection);
    let proto = connection.tcp_tx.proto();
    // Held posts are given up and told, a keyholder resigns, the floors are kept
    crate::gk_net::end(&crate::gk_net::GkLink::of(app, server, &connection)).await;

    // Stop any ongoing voice and screen capture. Bounded, as `stop_capture`
    // is: a wedged device must not hang the disconnect — and with it, through
    // the connect lock, every reconnect to this server.
    connection.transmitting.store(false, Ordering::Relaxed);
    connection
        .screen_share_active
        .store(false, Ordering::Relaxed);
    for task in [
        connection.capture_task.take(),
        connection.screen_capture_task.take(),
    ]
    .into_iter()
    .flatten()
    {
        let mut task = task;
        if tokio::time::timeout(std::time::Duration::from_secs(2), &mut task)
            .await
            .is_err()
        {
            warn!("capture task did not stop within 2 s, leaving it behind");
            task.abort();
        }
    }

    // Close capture session (stops screen capture)
    connection.capture_session = None;

    connection.files.close();
    // Send graceful disconnect, then drop tcp_tx so writer can flush and exit
    let _ = send_tcp_message(&connection.tcp_tx, &ClientMessage::Disconnect).await;
    drop(connection.tcp_tx);

    // Give the writer task a moment to flush the disconnect message
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // Now abort remaining background tasks, and wait for them to stop: the sessions and what
    // was read go to the next connection only once nothing reads here any more. A relay may
    // hold a post back until it sees the Disconnect, and one read after the copy would open
    // again there (review 6).
    for task in &connection.tasks {
        task.abort();
    }
    let until = tokio::time::Instant::now() + std::time::Duration::from_millis(500);
    for task in connection.tasks {
        if tokio::time::timeout_at(until, task).await.is_err() {
            warn!("a connection task did not stop within 500 ms of its abort");
        }
    }
    keep_sessions(
        state,
        server,
        connection.account.as_deref(),
        proto,
        &connection.signal,
    );

    // Drop voice/video/screen-audio channels (the aborted mixer task
    // owned and released the playback stream)
    drop(connection.voice_tx);
    drop(connection.video_tx);
    drop(connection.screen_audio_tx);

    // Tell the server right away (otherwise it holds the username until
    // its idle timeout and a quick reconnect gets "already taken")
    connection.conn.close().await;
}

/// How long a quit waits for its servers to hear that it is going (L-5).
pub(crate) const QUIT_GOODBYE: std::time::Duration = std::time::Duration::from_secs(1);

/// The app is quitting (the tray's Quit, closing the window without a tray, an update's
/// restart): every connection ends as Disconnect ends it (`teardown`), so its relay lets the
/// session go now. A quit used to close none: the relay kept the session until its idle
/// timeout, 35 to 40 s, in which a keyholder that was gone was still given dues, a joiner
/// waited for voice keys and a quick restart's first sign-in was refused (L-5).
///
/// The microphone closes first, wherever it is open, before anything goes out: a quit
/// mid-call closes it at once, as a Leave does (dive 6 F10). Then every server's goodbye
/// side by side, and none waited for past `QUIT_GOODBYE`: a relay that does not answer never
/// holds the quit up. A second quit (the tray's 3 s fallback beside the page's own) waits for
/// the first's goodbyes and finds nothing left to close.
///
/// The page still lists every server, and the goodbye's own end of each link is not a lost
/// one: from here no `connection-lost` is told (`emit_lost`), or the quit would greet itself
/// with the lost sound and toast, and a reconnect that can sign in again before the exit.
///
/// Answers the servers it closed, for `quit_undone`.
pub(crate) async fn quit_all(state: &AppState, app: &tauri::AppHandle) -> Vec<String> {
    static ONE_QUIT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    QUITTING.store(true, Ordering::SeqCst);
    let _one = ONE_QUIT.lock().await;
    // Under one lock with the drain: no capture starts on a connection in between
    let all: Vec<_> = {
        let mut conns = state.connections.write().await;
        for c in conns.values() {
            c.transmitting.store(false, Ordering::Relaxed);
            c.screen_share_active.store(false, Ordering::Relaxed);
        }
        conns.drain().collect()
    };
    let servers: Vec<String> = all.iter().map(|(server, _)| server.clone()).collect();
    if all.is_empty() {
        return servers;
    }
    let mut goodbyes = tokio::task::JoinSet::new();
    for (server, connection) in all {
        let app = app.clone();
        goodbyes.spawn(async move {
            let state = app.state::<AppState>();
            teardown(&state, &app, &server, connection).await;
            info!(server, "disconnected: the app is quitting");
        });
    }
    if !all_within(goodbyes, QUIT_GOODBYE).await {
        warn!("quitting before every server heard the goodbye");
    }
    servers
}

/// The app is on its way out (`quit_all`): no link it closes is told as lost. Cleared only by
/// `quit_undone`.
pub(super) static QUITTING: AtomicBool = AtomicBool::new(false);

/// The link to `server` ended without our asking: the page says so and reconnects. Not while
/// the app quits (`quit_all`).
pub(super) fn emit_lost(app: &tauri::AppHandle, server: &str, reason: impl Into<String>) {
    lost_unless(&QUITTING, server, reason.into(), |payload| {
        emit_server(app, server, "connection-lost", payload)
    });
}

/// `tell` the page a link is lost, unless the app is `quitting`.
pub(super) fn lost_unless(
    quitting: &AtomicBool,
    server: &str,
    reason: String,
    tell: impl FnOnce(serde_json::Value),
) {
    if quitting.load(Ordering::SeqCst) {
        info!(
            server,
            reason, "link ended while quitting: not told as lost"
        );
        return;
    }
    tell(serde_json::json!({ "reason": reason }));
}

/// A quit that did not happen after all (an update that could not be installed): the servers
/// `quit_all` closed are told lost, and the page signs in to them again.
#[cfg(not(target_os = "android"))]
pub(crate) fn quit_undone(app: &tauri::AppHandle, servers: &[String], reason: &str) {
    QUITTING.store(false, Ordering::SeqCst);
    for server in servers {
        emit_lost(app, server, reason);
    }
}

/// Waits for every job, `within` at most; whether all of them ended. One left is dropped
/// with the set, which aborts it.
pub(super) async fn all_within(
    mut jobs: tokio::task::JoinSet<()>,
    within: std::time::Duration,
) -> bool {
    tokio::time::timeout(within, async { while jobs.join_next().await.is_some() {} })
        .await
        .is_ok()
}

/// Posts that waited for a check, a person's answer or the pins go with the connection, and
/// they showed as sent. By name: the page has forgotten this connection's ids by now.
pub(super) fn tell_undelivered(
    app: &tauri::AppHandle,
    server: &str,
    connection: &ActiveConnection,
) {
    let lost = connection
        .signal
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .channels
        .live_end();
    if lost.is_empty() {
        return;
    }
    let channels = connection
        .channels
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    for (channel_id, expired) in lost {
        let name = channels
            .iter()
            .find(|c| c.channel_id == channel_id)
            .map(|c| c.name.as_str());
        emit_server(
            app,
            server,
            "channel-undelivered",
            serde_json::json!({ "channel_id": channel_id, "expired": expired, "name": name }),
        );
    }
}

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
