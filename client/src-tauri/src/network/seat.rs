//! Our seat in voice on this connection: claimed only after an ask of ours, left at a leave, a
//! move or a loss, the room's proximity, and what a connection leaving voice lets go of (the
//! microphone, our share, how we heard people).

use super::*;

/// Forget that `server` holds voice, if it does. Returns whether it did.
pub(super) fn clear_voice(state: &AppState, server: &str) -> bool {
    let mut voice = state
        .voice_server
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if voice.as_deref() == Some(server) {
        *voice = None;
        true
    } else {
        false
    }
}

/// Voice ended, so nobody is holding the microphone any more: not the user's
/// key, not a game's. Both flags outlive a connection (they are app state),
/// and a game's hold that survived would sit there refusing to let the user's
/// own key close the next capture.
pub(crate) fn release_holds(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    state.ptt_user.store(false, Ordering::Relaxed);
    if state.ptt_sdk.swap(false, Ordering::Relaxed) {
        let _ = app.emit("sdk-transmit", serde_json::json!({ "held": false }));
    }
    PTT_KEYS.set(false);
}

/// Our side of a screen share on a connection that is leaving voice. The
/// capture stops on its flag by itself (nobody here may wait for it), and the
/// portal session goes with it, so the system's "sharing your screen"
/// indicator does not outlive the call. Returns whether a share was running.
pub(super) fn end_screen_share(c: &mut ActiveConnection) -> bool {
    c.screen.active.store(false, Ordering::Relaxed);
    c.screen_capture_task = None;
    c.capture_session = None;
    c.watching_user_id = None;
    std::mem::replace(&mut c.is_screen_sharing, false)
}

/// How we hear each person, on a connection leaving voice: a user id is somebody
/// else next time. The mixer's stores forget them at this point too (`clearMixer`),
/// so someone left silent here would stay so with the UI at 100%. Not on a move
/// between this server's rooms. `audio.attach` does the same in the browser.
pub(super) fn forget_people(c: &ActiveConnection) {
    c.user_volumes
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    c.user_fx
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

/// This connection's server confirmed a voice channel: voice is here now.
///
/// The latest confirmation wins. If another server held voice, it is left
/// right here — its microphone stops, its mixer closes the playback stream,
/// and its server is asked to take us out of the room. This is the one place
/// the backend leaves voice on its own, which also covers joins the UI never
/// asked for (a game's `hello`, the auto-join after creating a channel).
pub(super) async fn claim_voice(app: &tauri::AppHandle, server: &str, is_voice: &Arc<AtomicBool>) {
    let state = app.state::<AppState>();
    let mut conns = state.connections.write().await;
    // A connection on its way out is no longer the entry under its id, and a
    // join it confirms while dying must not take voice from anybody.
    if !conns
        .get(server)
        .is_some_and(|c| Arc::ptr_eq(&c.is_voice, is_voice))
    {
        return;
    }
    let previous = state
        .voice_server
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .replace(server.to_string());
    let moved = previous.filter(|p| p != server);
    if let Some(other) = moved.as_deref().and_then(|p| conns.get_mut(p)) {
        other.is_voice.store(false, Ordering::Relaxed);
        if other.transmitting.swap(false, Ordering::Relaxed) {
            // So the room we leave hears the phrase end rather than a stall
            let eot = end_of_transmission(other.session_id, &other.voice_sequence, &other.voice_tx);
            let _ = other.voice_tx.try_send(eot);
        }
        if end_screen_share(other) {
            let _ = send_tcp_message(&other.tcp_tx, &ClientMessage::StopScreenShare).await;
        }
        if other.screen.watching_user_id.swap(0, Ordering::Relaxed) != 0 {
            let _ = send_tcp_message(&other.tcp_tx, &ClientMessage::StopWatchingScreenShare).await;
        }
        // Only the connection that carries the call watches cameras, or has one on: our camera's
        // device closes with the call it was on (privacy rule 3)
        other.cameras.forget();
        other.camera.stop(true);
        forget_people(other);
        // A game driving the old room is detached now, before this claim
        // lets a `hello` waiting on this server return and subscribe afresh.
        // Left for the old server's leave to do, the Detached would land on
        // that new subscription and wipe the hello it just completed.
        if disarm_spatial(&other.spatial) {
            state.sdk_event(crate::app_state::SdkEvent::Detached);
        }
        // ponytail: asked once, never retried. A refusal (the join budget is
        // channel_budget+4 with a 2/s refill) leaves us standing in that room
        // with nothing open — the microphone and the speakers there closed
        // above — until the user leaves it themselves.
        let _ = send_tcp_message(
            &other.tcp_tx,
            &ClientMessage::JoinChannel {
                channel_id: 0,
                password: None,
            },
        )
        .await;
        info!(from = ?moved, to = server, "voice moved to another server");
    }
    // Still under the lock: two servers confirming at once must end with one
    // of them audible, and the later claim is the one that clears the other.
    is_voice.store(true, Ordering::Relaxed);
    drop(conns);
    if moved.is_some() {
        release_holds(app);
    }
    // Push-to-talk keeps the microphone open in the call (desktop), so the
    // first press does not wait for the device either (FA-2 F10: 0.42 s here)
    let app = app.clone();
    tokio::spawn(async move {
        let state = app.state::<AppState>();
        crate::network::capture::settle_ptt_mic(&state, app.clone()).await;
    });
}

/// This connection is in no voice channel any more — its server confirmed
/// channel 0 (the leave we asked for, a kick, an admin move), or the link
/// died. The microphone closes whatever held it open: a voice-activated
/// capture would otherwise go on sending into nowhere.
pub(super) async fn leave_voice(
    app: &tauri::AppHandle,
    server: &str,
    is_voice: &Arc<AtomicBool>,
    transmitting: &AtomicBool,
) {
    transmitting.store(false, Ordering::Relaxed);
    is_voice.store(false, Ordering::Relaxed);
    let state = app.state::<AppState>();
    if let Some(c) = state
        .connections
        .write()
        .await
        .get_mut(server)
        .filter(|c| Arc::ptr_eq(&c.is_voice, is_voice))
    {
        end_screen_share(c);
        c.cameras.forget();
        // Leaving voice closes our camera's device (privacy rule 3)
        c.camera.stop(true);
        forget_people(c);
    }
    if clear_voice(&state, server) {
        release_holds(app);
    }
}

/// The user's own leave (`join_channel` to the lobby) ends the call on this
/// connection here and now, as a disconnect does: the microphone, the
/// speakers, the holds on them, and voice itself, so nothing opens the
/// microphone again before the server seats us anew (which takes an ask).
/// It used to close only when the server's answer came, and a server that
/// never answered kept a voice-activated microphone open after the user
/// pressed Leave (dive 6 F10). A leave the server refuses (its join budget)
/// is sent again on its `ChannelError` (review F10-R1); the room's own state
/// still waits for the answer (`leave_voice`).
pub(crate) async fn leave_voice_now(state: &AppState, app: &tauri::AppHandle, server: &str) {
    // In the order `start_capture` takes them: a device still opening is
    // closed once it is open
    let _gate = state.mic_gate.lock().await;
    let (task, eot) = {
        let mut conns = state.connections.write().await;
        let Some(c) = conns
            .get_mut(server)
            .filter(|c| c.is_voice.load(Ordering::Relaxed))
        else {
            return; // the call is elsewhere, or there is none
        };
        c.is_voice.store(false, Ordering::Relaxed);
        c.cameras.forget();
        c.camera.stop(true);
        let was = c.transmitting.swap(false, Ordering::Relaxed);
        (
            c.capture_task.take(),
            was.then(|| (c.session_id, c.voice_tx.clone(), c.voice_sequence.clone())),
        )
    };
    if clear_voice(state, server) {
        release_holds(app);
    }
    // Bounded, as `stop_capture` is, with `connections` free
    if let Some(task) = task {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), task).await;
    }
    // Behind the last voice frame, so the room hears the phrase end
    if let Some((session_id, voice_tx, voice_sequence)) = eot {
        let eot = end_of_transmission(session_id, &voice_sequence, &voice_tx);
        let _ = voice_tx.send(eot).await;
    }
    info!(
        server,
        "left voice: the microphone closed before the server's answer"
    );
}

/// How long an ask for a voice seat stays good: the server's answer is one
/// round trip away, a game's `hello` waits up to its own join timeout.
pub(super) const VOICE_ASK_TTL_MS: u64 = 10_000;

/// We are about to ask this connection's server for a voice seat. Called
/// before the request goes out, so the answer cannot beat it.
/// Whether a join of `channel_id` would move nobody: this connection stands in that voice
/// room and carries the call. Such a join is not sent, and costs nothing here (our share,
/// what we watch): a relay before 1.18.0-rc.2 took it as a leave and a join, which exited
/// our seat in the room's keys and left us deaf and unheard there. Standing in the room
/// while the call is on another server, the join is our way back and does go out. The
/// browser's `call.ts` `standsIn`.
pub(crate) fn stands_in(c: &ActiveConnection, channel_id: u32) -> bool {
    join_moves_nobody(
        channel_id,
        c.current_channel_id.load(Ordering::Relaxed),
        c.is_voice.load(Ordering::Relaxed),
    )
}

/// [`stands_in`]'s rule: a join of the room the call stands in (`current`, `holds_voice`).
/// Never the lobby: that join is the leave.
pub(super) fn join_moves_nobody(channel_id: u32, current: u32, holds_voice: bool) -> bool {
    channel_id != 0 && holds_voice && channel_id == current
}

/// Asks for a voice seat not answered yet, oldest first: one ask a seat, so two joins
/// clicked within one round trip both land (the browser keeps the same list, session.ts).
/// Since dive 6 F7 a move on the connection that carries the call needs an ask as well, and
/// one slot spent by the first seat refused the second (review F7-R1).
pub type VoiceAsks = std::sync::Mutex<std::collections::VecDeque<u64>>;

/// A handful is all a person clicks within the ask's life.
pub(super) const VOICE_ASKS_MOST: usize = 8;

pub fn ask_voice(asked_at: &VoiceAsks) {
    let mut asks = asked_at.lock().unwrap_or_else(PoisonError::into_inner);
    asks.push_back(screenshare::epoch_ms().max(1));
    while asks.len() > VOICE_ASKS_MOST {
        asks.pop_front();
    }
}

/// Whether a voice seat the server just gave us was asked for, spending the
/// ask: one ask pays for one seat.
pub(super) fn take_voice_ask(asked_at: &VoiceAsks) -> bool {
    let now = screenshare::epoch_ms();
    let mut asks = asked_at.lock().unwrap_or_else(PoisonError::into_inner);
    while asks.front().is_some_and(|t| !voice_ask_fresh(*t, now)) {
        asks.pop_front();
    }
    asks.pop_front().is_some()
}

pub(super) fn voice_ask_fresh(asked_at: u64, now: u64) -> bool {
    asked_at != 0 && now.saturating_sub(asked_at) < VOICE_ASK_TTL_MS
}

/// Whether a voice seat in `channel_id`, from a server whose connection stands in `current`
/// and does (`holds_voice`) or does not carry the call, is taken only on an ask of ours.
///
/// Every seat but the lobby and the room the call already stands in. The relay that carries
/// the call used to be let move it between its rooms unasked, and the open microphone went
/// along into a room whose members it chose (dive 6 F7). No honest relay does that: it seats
/// a session where the session asked (a join, a created channel, an accepted invite, a
/// game's `hello`, each of which asks here) and a kick goes to the lobby.
pub(super) fn seat_wants_ask(channel_id: u32, current: u32, holds_voice: bool) -> bool {
    channel_id != 0 && !(holds_voice && channel_id == current)
}

/// A channel switch: drop the old room and take on the new channel's mode.
/// Mirrors `AudioEngine.onChannelChanged` in the browser backend — a layout
/// (and our own sharing) belongs to the channel it was made in, even when the
/// next channel happens to have the same mode.
pub(super) fn on_channel_changed(
    spatial: &Arc<std::sync::Mutex<crate::app_state::SpatialState>>,
    cache: &Arc<std::sync::Mutex<Vec<ChannelInfo>>>,
    channel_id: u32,
    app_handle: &tauri::AppHandle,
    server: &str,
    is_voice: &AtomicBool,
) {
    let was_driven = disarm_spatial(spatial);
    // Told rather than inferred: a mod that has gone quiet would otherwise keep
    // receiving who-speaks-when for the channel the user just moved into, right
    // up until its socket dies.
    //
    // Only when a game was actually driving. A `hello` that has to join its
    // channel *causes* this call, and telling the socket it was detached from
    // the join it just asked for left it with no user id: no talk pushes, and
    // `transmit` answered "send hello first" until the mod said hello twice.
    //
    // Not gated on voice like the other SDK events: only the connection a
    // game drives has `sdk_channel` set. When voice moves to another server,
    // `claim_voice` disarms the old one on the spot, so its leave arriving
    // later finds nothing driven here and cannot detach a hello made since.
    app_handle.state::<AppState>().sdk_event(if was_driven {
        crate::app_state::SdkEvent::Detached
    } else {
        crate::app_state::SdkEvent::Moved
    });
    apply_channel_proximity(spatial, cache, channel_id, app_handle, server, is_voice);
}

/// Take the game's hands off a connection's spatial state: the channel it
/// drove is gone, or voice is. Returns whether a game was driving it.
pub(super) fn disarm_spatial(spatial: &std::sync::Mutex<crate::app_state::SpatialState>) -> bool {
    let mut sp = match spatial.lock() {
        Ok(s) => s,
        Err(poisoned) => poisoned.into_inner(),
    };
    // A game drives one channel: somewhere else its ids match nobody, and
    // leaving culling armed would silence everyone here. The mod's next
    // update is refused and tells it to say hello again.
    let was_driven = sp.sdk_channel.is_some();
    sp.sdk_active = false;
    // Before `sync`, not after: `clear_positions` hands a beaconing game's
    // borrowed sharing back to whatever the user's own switch said, and
    // doing it the other way round re-armed their position sync in the
    // channel they just walked into.
    sp.clear_positions();
    sp.sync = false;
    was_driven
}

/// Point the mixer at the proximity mode of the channel we are in. Leaving a
/// proximity channel drops every placement, so a stale layout can never leak
/// into the next channel.
pub(super) fn apply_channel_proximity(
    spatial: &Arc<std::sync::Mutex<crate::app_state::SpatialState>>,
    cache: &Arc<std::sync::Mutex<Vec<ChannelInfo>>>,
    channel_id: u32,
    app_handle: &tauri::AppHandle,
    server: &str,
    is_voice: &AtomicBool,
) {
    let mode = cache
        .lock()
        .ok()
        .and_then(|list| {
            list.iter()
                .find(|c| c.channel_id == channel_id)
                .map(|c| c.proximity)
        })
        .unwrap_or(ProximityMode::Off);

    let changed = {
        let mut sp = match spatial.lock() {
            Ok(s) => s,
            Err(poisoned) => poisoned.into_inner(),
        };
        if sp.mode == mode {
            return;
        }
        sp.mode = mode;
        if mode == ProximityMode::Off {
            sp.sync = false;
            sp.clear_positions();
        }
        true
    };
    if changed {
        emit_server(
            app_handle,
            server,
            "proximity-mode",
            serde_json::json!({"channel_id": channel_id, "mode": mode}),
        );
        // The same news for a game: `proximity` is the field docs/SDK.md tells
        // a mod to read, and until now it was only ever answered, never pushed.
        // Only from the voice connection — a game plays in that one call.
        if is_voice.load(Ordering::Relaxed) {
            app_handle
                .state::<AppState>()
                .sdk_event(crate::app_state::SdkEvent::Proximity { mode });
        }
    }
}
