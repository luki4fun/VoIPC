//! The live path's task: the frames keying holds back, run when their turn comes, on its clock.

use super::*;
use voipc_protocol::messages::AccountReply;

/// What the live path asked for: the pins checked first, then its frames and events.
pub(crate) async fn run_live(
    app_handle: &tauri::AppHandle,
    server: &str,
    tcp_tx: &ControlTx,
    signal: &std::sync::Mutex<SignalState>,
    account: Option<&crate::account::AccountLink>,
    out: voipc_crypto::LiveOut,
) {
    if let Some(link) = account {
        link.session().note_gated_people(&out.gated_people);
        for seen in out.seen {
            let a = link
                .session()
                .note_person(seen.user_id, seen.account, &seen.name);
            crate::account::run(app_handle, server, tcp_tx, a).await;
            if let Some(key) = seen.identity {
                let a = link.session().check_identity(seen.user_id, &key);
                crate::account::run(app_handle, server, tcp_tx, a).await;
            }
        }
        for (user_id, key) in out.check {
            let a = link.session().check_identity(user_id, &key);
            crate::account::run(app_handle, server, tcp_tx, a).await;
        }
    }
    for m in &out.send {
        let _ = tcp_tx.send(m);
    }
    for (name, payload) in out.emit {
        emit_server(app_handle, server, name, payload);
    }
    let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
    for user_id in out.made {
        sig.session_up(user_id);
    }
    for user_id in out.gone {
        sig.established_sessions.remove(&user_id);
    }
    if out.work {
        sig.live_wake.notify_one();
    }
}

/// One frame of the live path, through `ChannelKeying`, and whatever it says to do.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_live_frame(
    msg: &ServerMessage,
    app_handle: &tauri::AppHandle,
    server: &str,
    tcp_tx: &ControlTx,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    account: Option<&crate::account::AccountLink>,
    channel_id_store: &AtomicU32,
    channels_snapshot: &Arc<std::sync::Mutex<Vec<ChannelInfo>>>,
) {
    let own_channel = channel_id_store.load(Ordering::Relaxed);
    let now = voipc_crypto::time::now_millis();
    let Some(out) = with_keys(signal, |stores, keying| {
        keying.live_frame(stores, own_channel, msg, now)
    }) else {
        return;
    };
    if let Some(link) = account {
        let log_of = |channel_id: u32| {
            channels_snapshot
                .lock()
                .ok()
                .and_then(|c| {
                    c.iter()
                        .find(|ch| ch.channel_id == channel_id)
                        .map(|ch| ch.log.clone())
                })
                .unwrap_or_default()
        };
        // Told someone is gone: our chain there ends at our next post, whatever the relay
        // says after this
        if let ServerMessage::MemberGone {
            channel_id,
            user_id,
        } = msg
        {
            let log = log_of(*channel_id);
            if !log.is_empty() {
                link.session().member_gone(&log, *user_id);
            }
        }
        for channel_id in &out.gated {
            let log = log_of(*channel_id);
            if !log.is_empty() {
                link.session().note_gated_log(&log);
            }
        }
        // Channels newly followed: keep their logs, all in one frame, and read what they kept
        let logs: Vec<String> = out
            .entered
            .iter()
            .map(|c| log_of(*c))
            .filter(|l| !l.is_empty())
            .collect();
        if !logs.is_empty() {
            let a = link.session().enter_many(&logs);
            crate::account::run(app_handle, server, tcp_tx, a).await;
        }
    }
    run_live(app_handle, server, tcp_tx, signal, account, out).await;
}

/// The live path's own clock and its key frames. One frame in the queue at a time, whatever
/// the job's size, and in a call a pause as long as the frame took: `yield_to_voice`'s rule,
/// since a burst of them queues ahead of voice on the way out.
pub(super) async fn live_task(
    app_handle: tauri::AppHandle,
    server: Arc<str>,
    signal: Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: ControlTx,
    is_voice: Arc<AtomicBool>,
    account: Option<Arc<crate::account::AccountLink>>,
) {
    let wake = signal
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .live_wake
        .clone();
    let mut second = tokio::time::interval(std::time::Duration::from_secs(1));
    second.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = second.tick() => {
                let now = voipc_crypto::time::now_millis();
                if let Some(out) = with_keys(&signal, |stores, keying| keying.live_tick(stores, now)) {
                    run_live(&app_handle, &server, &tcp_tx, &signal, account.as_deref(), out).await;
                }
            }
            _ = wake.notified() => {}
        }
        loop {
            tcp_tx.drained().await;
            let in_call = is_voice.load(Ordering::Relaxed);
            let now = voipc_crypto::time::now_millis();
            let frame = with_keys(&signal, |stores, keying| {
                keying.live_next_frame(
                    stores,
                    now,
                    in_call,
                    voipc_crypto::channel_state::WRAPS_A_FRAME,
                )
            })
            .flatten();
            let Some(frame) = frame else {
                break;
            };
            let started = std::time::Instant::now();
            if tcp_tx.send(&frame).is_err() {
                return;
            }
            tcp_tx.drained().await;
            if in_call {
                let pause = started.elapsed().min(std::time::Duration::from_secs(10));
                tokio::time::sleep(pause).await;
            }
        }
        // A wrap in a session kept from before names its peer's identity only now
        crate::account::check_seen(&app_handle, &server, account.as_deref(), &signal, &tcp_tx)
            .await;
    }
}

/// `ServerMessage::Account`.
pub(super) async fn on_account(cx: &ConnCtx, reply: AccountReply) {
    let app_handle = &cx.app;
    let channel_id_store = &cx.channel_id;
    let signal = &cx.signal;
    let tcp_tx = &cx.tcp_tx;
    let gk = &cx.gk;
    let server: &str = &cx.server;
    let account = cx.account.as_deref();
    match account {
        Some(link) => {
            crate::account::on_reply(gk, link, reply).await;
            // The pages of pins came in: the key jobs that waited for them
            if link.session().take_pins_in() {
                let own_channel = channel_id_store.load(Ordering::Relaxed);
                let now = voipc_crypto::time::now_millis();
                let out = with_keys(signal, |stores, keying| {
                    keying.live_pins_in(stores, own_channel, now)
                });
                if let Some(out) = out {
                    run_live(app_handle, server, tcp_tx, signal, account, out).await;
                }
            }
        }
        None => debug!("account reply on a guest connection, ignoring"),
    };
}
