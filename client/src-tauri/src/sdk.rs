//! Game SDK: a loopback WebSocket a game mod connects to, so the game can
//! place every player in the voice mix.
//!
//! This is the open replacement for the TeamSpeak plugins RP servers use today
//! (SaltyChat, YACA, TokoVOIP): same shape — a page inside the game runtime
//! opens a socket to 127.0.0.1 and pushes a bulk position update a few times a
//! second — but no plugin to install, no license server, and players are
//! addressed by their VoIPC user id instead of by matching nicknames.
//!
//! Wire protocol (one JSON object per text frame), documented in docs/SDK.md:
//!
//! game → VoIPC
//!   {"type":"hello","sdk":1,"game":"fivem","resource":"my-voice",
//!    "server":"rp.example.com:9987","channel":"Ingame","password":"…"}
//!   {"type":"update","self":{"pos":[x,y,z],"fwd":[fx,fy],"reverb":0,"underwater":0},
//!    "players":[{"id":42,"pos":[x,y,z],"range":8.0,"volume":1.0,"muffle":0},
//!               {"id":7,"mode":"radio","volume":0.8}]}
//!   {"type":"ping"} {"type":"bye"}
//!
//! VoIPC → game
//!   {"type":"state","state":"ingame","user_id":42,"username":"Luki#0420",
//!    "channel":"Ingame","proximity":"3d","muted":false,"deafened":false,
//!    "version":"1.18.2","sdk":1,
//!    "capabilities":["spatial","direct","volume","muffle","radio","phone","talk",
//!                    "reverb","underwater"]}
//!   {"type":"talk","user_id":42,"speaking":true}
//!   {"type":"self","muted":false,"deafened":false,"speaking":true}
//!   {"type":"user","user_id":7,"muted":true}
//!   {"type":"pong"} {"type":"error","code":"…","reason":"…"}
//!   {"type":"state","state":"returned"}
//!
//! Security: the listener binds loopback only, is off until the user turns it
//! on in Settings, and rejects browser origins that are not a known game
//! runtime (any web page can open a WebSocket to localhost). It exposes
//! positions and talk state and nothing else — no chat, no keys, no channel
//! joins beyond the one named in `hello`.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use tauri::{Emitter, Manager};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tracing::{info, warn};

use l4f_audio::spatial::Listener;
use voipc_game::{
    beacon_mode, facing, may_move, origin_allowed, owner_conflict, parse_frame, pick_server,
    releases_transmit, reverb_water_from, short_name, sources_from, transmit_step, Frame,
    GameMessage, Hello, Owner, TxStep, Update, MIN_UPDATE_GAP,
};
use voipc_protocol::types::ProximityMode;
use voipc_protocol::ws;

use crate::app_state::{AppState, Motion, SdkEvent, MAX_GLIDE, MIN_GLIDE};

/// Largest HTTP upgrade request we read before giving up.
const MAX_HANDSHAKE: usize = 8 * 1024;
/// A connection has this long to finish its HTTP upgrade.
const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// No frame at all for this long (a live mod pings) closes the socket.
const IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// A mod that takes nothing for this long while we have a frame for it closes the socket: it is
/// on this machine, and reads at once or has hung.
const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Sockets served at once, across every origin. One game needs one; the rest is
/// slack for a reconnect racing a dying socket, and for the shims and test
/// pages a server may have open beside it. The cap that actually protects the
/// game is [`MAX_PER_ORIGIN`]; this one only bounds file descriptors.
const MAX_CONNECTIONS: usize = 8;
/// Sockets **one origin** may hold at once. Every `https://cfx-nui-*` page on a
/// FiveM server is a trusted origin, so without this any third-party script
/// there could open the lot and keep them alive with `ping` — and the voice
/// resource's next restart would be answered 503 for the rest of the session,
/// with nothing in Settings to say why. Two, because a resource restarting
/// opens its new socket while its old one is still dying.
const MAX_PER_ORIGIN: usize = 2;
/// How long `hello` waits for the server to confirm the channel join.
const JOIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
/// Shortest gap between two `hello` frames. Each one may send a JoinChannel to
/// the server, whose password limiter is 3 burst / 1 per second, and each
/// refusal raises a toast — so a hello loop is a way to paper the UI.
const MIN_HELLO_GAP: std::time::Duration = std::time::Duration::from_secs(1);
/// Frames a socket may send in one second. A game sends a position update a
/// tick and a ping now and then; far fewer than this.
const MAX_FRAMES_PER_SEC: u32 = 200;
/// Longest a game may hold the user's push-to-talk down before it has to ask
/// again. A radio key nobody is pressing must not be able to leave a
/// microphone open, whatever the mod believes about its own state.
const TRANSMIT_HOLD_MAX: std::time::Duration = std::time::Duration::from_secs(60);
/// What this build actually renders; scripts read it instead of guessing.
const CAPABILITY_BASE: &[&str] = &[
    "spatial",
    "direct",
    "volume",
    "muffle",
    "talk",
    "reverb",
    "underwater",
    "layers",
    "pan",
    "delay",
    // Both need the user's consent as well as this build's support, and the
    // refusal names the setting. Advertised anyway: a mod that cannot tell
    // "this build cannot" from "this player has not allowed it" would give up
    // on the first, and the second is the player's to change while it runs.
    "beacon",
    "transmit",
];

/// The base list plus every preset id, so a mod can probe for exactly the chain
/// it wants to use. Built from the table rather than written out, so adding a
/// chain cannot forget to announce it. `radio` and `phone` are still in here —
/// they are preset ids — so no existing feature probe changes meaning.
fn capabilities() -> &'static Vec<&'static str> {
    static CAPABILITIES: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    CAPABILITIES.get_or_init(|| {
        CAPABILITY_BASE
            .iter()
            .copied()
            .chain(l4f_audio::mixer::PRESETS.iter().map(|p| p.id))
            .collect()
    })
}

/// Everything a `mode` may be, which is not the same list as `capabilities`:
/// that one carries feature flags too, and a mod offering its user a dropdown
/// of "radio, phone, layers, pan" is what happens when the two are conflated.
fn modes() -> &'static Vec<&'static str> {
    static MODES: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    MODES.get_or_init(|| {
        ["spatial", "direct", "off"]
            .into_iter()
            .chain(l4f_audio::mixer::PRESETS.iter().map(|p| p.id))
            .collect()
    })
}

// ── The listener ─────────────────────────────────────────────────────────

/// Watches the `sdk_enabled` setting and runs the listener while it is on.
pub fn spawn(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut running: Option<tauri::async_runtime::JoinHandle<()>> = None;
        let mut bound_port: u16 = 0;
        loop {
            let (enabled, port) = {
                let state = app.state::<AppState>();
                let config = state.config();
                (config.sdk_enabled, config.sdk_port)
            };

            let wants_restart = running.is_some() && (!enabled || port != bound_port);
            if wants_restart {
                if let Some(handle) = running.take() {
                    handle.abort();
                    info!("game SDK listener stopped");
                    // Aborting takes the connections with it, and an aborted
                    // task runs no teardown: hand the mix back here — the
                    // microphone first. Switching the integration off is the
                    // documented escape hatch, so it must not be the one path
                    // that leaves a game's push-to-talk held for ever.
                    release_transmit(&app).await;
                    clear_sdk_positions(&app).await;
                    if let Ok(mut game) = app.state::<AppState>().sdk_game.lock() {
                        *game = None;
                    }
                    let _ = app.emit(
                        "sdk-status",
                        serde_json::json!({"connected": false, "game": "", "resource": ""}),
                    );
                }
            }
            if !enabled {
                publish_listening(&app, None);
            }
            if enabled && running.is_none() {
                match TcpListener::bind(("127.0.0.1", port)).await {
                    Ok(listener) => {
                        info!(port, "game SDK listening on 127.0.0.1");
                        bound_port = port;
                        publish_listening(&app, None);
                        running = Some(tauri::async_runtime::spawn(accept_loop(
                            listener,
                            app.clone(),
                        )));
                    }
                    Err(e) => {
                        // Retried every second, so the message is published
                        // only when it changes — otherwise this would spam
                        // the UI once a second forever.
                        warn!(port, "game SDK could not bind 127.0.0.1: {e}");
                        publish_listening(
                            &app,
                            Some(format!("could not listen on 127.0.0.1:{port}: {e}")),
                        );
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
}

/// Record why the listener is not running (or that it is), and tell Settings
/// when that changes. Called once a second, so it must stay quiet otherwise.
fn publish_listening(app: &tauri::AppHandle, error: Option<String>) {
    let state = app.state::<AppState>();
    let mut slot = match state.sdk_listen_error.lock() {
        Ok(s) => s,
        Err(poisoned) => poisoned.into_inner(),
    };
    if *slot == error {
        return;
    }
    *slot = error.clone();
    let _ = app.emit(
        "sdk-status",
        serde_json::json!({"listening": error.is_none(), "error": error}),
    );
}

type OwnerSlot = Arc<std::sync::Mutex<Owner>>;

fn owner_slot(owner: &OwnerSlot) -> Owner {
    owner.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// How many live sockets each origin holds. A native client sends no `Origin`,
/// and they are one class between themselves, exactly as the ownership rule
/// already treats them.
type OriginCounts = Arc<std::sync::Mutex<HashMap<Option<String>, usize>>>;

/// Is this origin already holding as many sockets as it may?
///
/// Free-standing so the rule can be read and tested without a listener.
fn origin_slots_full(counts: &HashMap<Option<String>, usize>, origin: &Option<String>) -> bool {
    counts.get(origin).copied().unwrap_or(0) >= MAX_PER_ORIGIN
}

/// One origin's slot, released however the connection ends — including a task
/// aborted when the integration is switched off.
struct OriginSlot {
    counts: OriginCounts,
    origin: Option<String>,
}

/// Claim a slot for this origin, or `None` if it already holds its share.
fn take_origin_slot(counts: &OriginCounts, origin: &Option<String>) -> Option<OriginSlot> {
    let mut map = counts.lock().unwrap_or_else(PoisonError::into_inner);
    if origin_slots_full(&map, origin) {
        return None;
    }
    *map.entry(origin.clone()).or_insert(0) += 1;
    Some(OriginSlot {
        counts: counts.clone(),
        origin: origin.clone(),
    })
}

impl Drop for OriginSlot {
    fn drop(&mut self) {
        let mut map = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = map.get_mut(&self.origin) {
            *n -= 1;
            // Dropped at zero rather than left at zero: `cfx-nui-<anything>` is
            // an allowed prefix, so a loop of fresh names would otherwise grow
            // this map for the life of the app.
            if *n == 0 {
                map.remove(&self.origin);
            }
        }
    }
}

/// Connections that never completed a `hello` (a port scan, a page from a
/// refused origin, `curl`) can no longer clear the owner's positions on their
/// way out.
async fn accept_loop(listener: TcpListener, app: tauri::AppHandle) {
    let owner: OwnerSlot = Arc::new(std::sync::Mutex::new(Owner::default()));
    let mut generation: u64 = 0;
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
    let per_origin: OriginCounts = Arc::new(std::sync::Mutex::new(HashMap::new()));
    // The connections belong to this loop: dropping the set (which is what
    // aborting this task does) aborts them too, so switching the integration
    // off in Settings really does disconnect the game rather than leaving it
    // driving the mix through a listener that no longer accepts.
    let mut connections = tokio::task::JoinSet::new();
    loop {
        // Reap finished connections so the set does not grow for the session
        while connections.try_join_next().is_some() {}
        let (stream, peer) = match listener.accept().await {
            Ok(pair) => pair,
            Err(e) => {
                warn!("game SDK accept failed: {e}");
                // A permanent error (out of file descriptors) would otherwise
                // spin this loop at full speed
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            }
        };
        if !peer.ip().is_loopback() {
            continue; // cannot happen on a loopback bind, but be explicit
        }
        // Nothing else limits sockets: without this a local process could open
        // them in a loop until the app runs out of file descriptors.
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            connections.spawn(async move {
                let mut stream = stream;
                reject(&mut stream, "503 Service Unavailable").await;
            });
            continue;
        };
        generation += 1;
        let my_generation = generation;
        let app = app.clone();
        let owner = owner.clone();
        let per_origin = per_origin.clone();
        connections.spawn(async move {
            let _permit = permit; // released when this connection ends
            if let Err(e) = serve(stream, &app, &owner, my_generation, &per_origin).await {
                info!("game SDK connection ended: {e}");
            }
            // Only the owner hands the mix back; a socket that was replaced by
            // a newer one, or never said hello, leaves the state alone.
            let was_owner = {
                let mut slot = owner.lock().unwrap_or_else(PoisonError::into_inner);
                if slot.generation == my_generation {
                    *slot = Owner::default();
                    true
                } else {
                    false
                }
            };
            if was_owner {
                // Whatever it was holding goes with it: a socket that dies
                // mid-transmission must not leave the microphone open.
                release_transmit(&app).await;
                clear_sdk_positions(&app).await;
                if let Ok(mut game) = app.state::<AppState>().sdk_game.lock() {
                    *game = None;
                }
                let _ = app.emit(
                    "sdk-status",
                    serde_json::json!({"connected": false, "game": "", "resource": ""}),
                );
            }
        });
    }
}

async fn serve(
    mut stream: TcpStream,
    app: &tauri::AppHandle,
    owner: &OwnerSlot,
    generation: u64,
    per_origin: &OriginCounts,
) -> anyhow::Result<()> {
    let allowed = {
        let state = app.state::<AppState>();
        let config = state.config();
        config.sdk_allowed_origins.clone()
    };
    // A socket that connects and then says nothing must not pin a task. The
    // third value is this origin's slot (see `MAX_PER_ORIGIN`), held for the
    // life of the connection and released by its `Drop` however it ends.
    let (mut buf, origin, _origin_slot) = tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        handshake(&mut stream, &allowed, per_origin),
    )
    .await
    .map_err(|_| anyhow::anyhow!("handshake timed out"))??;
    let (mut rd, mut wr) = stream.into_split();

    let mut bad_messages = 0u8;
    // The VoIPC user id we had when this game said hello. The server hands out
    // new ids on every connection, so after a reconnect the mod's ids name
    // nobody — and every player it lists would fall out of the mix silently.
    //
    // It is also the gate on every push: cleared when we stop driving (the
    // user changed channel, the server reconnected, another socket took the
    // mix), so a mod cannot keep reading who talks when in a channel the user
    // walked away from it into.
    let mut hello_user_id: Option<u32> = None;
    // The server that id belongs to. Ids are per server as well as per
    // connection, so the same number on another server is somebody else.
    let mut hello_server: Option<String> = None;
    // Where this socket's last `hello` put the player (server, channel id).
    // Once the user moves themselves, no game socket may move them back
    // (`AppState::sdk_placed`, shared); this one is `parked` until they return
    // to that channel on their own, and is then told so (`returned`).
    let mut hello_target: Option<(String, u32)> = None;
    let mut parked = false;
    // The ids this socket listed in its last update. A mod is told about the
    // players it placed, and about the user — not about everybody else in the
    // channel, which it has no other way to enumerate.
    let mut listed: std::collections::HashSet<u32> = std::collections::HashSet::new();
    // Rate gates; see MIN_UPDATE_GAP / MIN_HELLO_GAP.
    let mut last_update: Option<tokio::time::Instant> = None;
    // Frames this second, for `MAX_FRAMES_PER_SEC` (S-036).
    let mut frames = (tokio::time::Instant::now(), 0u32);
    // Consecutive `hello`s refused by the rate limit; see the arm below.
    let mut hello_floods = 0u8;
    // Is this socket holding the user's push-to-talk down, and since when?
    let mut holding_tx = false;
    let mut last_tx: Option<tokio::time::Instant> = None;
    // Mute, deafen and speaking as this socket last heard them, so every
    // `self` message it receives is complete.
    let mut own = Own::default();
    let mut events = app.state::<AppState>().sdk_events.subscribe();
    // A deadline, not a per-iteration timeout: the select loop goes round on
    // every talk event too, and a fresh `timeout` would restart the clock each
    // time — a wedged socket would then live as long as anyone kept talking.
    let mut deadline = tokio::time::Instant::now() + IDLE_TIMEOUT;

    loop {
        tokio::select! {
            // Nothing at all for IDLE_TIMEOUT means the mod (or the game) is
            // gone; a live one pings well inside that.
            read = tokio::time::timeout_at(deadline, read_frame(&mut rd, &mut buf)) => {
                deadline = tokio::time::Instant::now() + IDLE_TIMEOUT;
                let frame = match read {
                    Err(_) => { close(&mut wr, 1001).await; anyhow::bail!("idle for {IDLE_TIMEOUT:?}"); }
                    Ok(Err(e)) => { close(&mut wr, 1002).await; return Err(e); }
                    Ok(Ok(None)) => { close(&mut wr, 1000).await; return Ok(()); }
                    Ok(Ok(Some(f))) => f,
                };
                // A budget before any parse: a socket that floods frames at
                // loopback speed goes (S-036)
                let now = tokio::time::Instant::now();
                if now.duration_since(frames.0) >= std::time::Duration::from_secs(1) {
                    frames = (now, 0);
                }
                frames.1 += 1;
                if frames.1 > MAX_FRAMES_PER_SEC {
                    close(&mut wr, 1008).await;
                    anyhow::bail!("more than {MAX_FRAMES_PER_SEC} frames a second");
                }
                // An origin the user has since taken off the list loses its
                // socket at its next frame, not when it chooses to leave (S-031)
                if let Some(o) = &origin {
                    let still = {
                        let state = app.state::<AppState>();
                        let config = state.config();
                        origin_allowed(o, &config.sdk_allowed_origins)
                    };
                    if !still {
                        close(&mut wr, 1008).await;
                        anyhow::bail!("origin {o} is no longer allowed");
                    }
                }
                let text = match frame {
                    Frame::Text(text) => text,
                    Frame::Ping(payload) => { write_frame(&mut wr, 0xA, &payload).await?; continue; }
                    Frame::Close | Frame::Other => continue,
                };

                match serde_json::from_str::<GameMessage>(&text) {
                    Ok(GameMessage::Hello(hello)) => {
                        bad_messages = 0;
                        let now = tokio::time::Instant::now();
                        let too_soon = {
                            let state = app.state::<AppState>();
                            let mut last = state.sdk_last_hello.lock().unwrap_or_else(PoisonError::into_inner);
                            let soon = last.is_some_and(|t| now.duration_since(t) < MIN_HELLO_GAP);
                            if !soon {
                                *last = Some(now);
                            }
                            soon
                        };
                        if too_soon {
                            send_json(&mut wr, &error("rate_limited", "one hello per second"))
                                .await?;
                            // A mod that answers the refusal with another hello
                            // is a loop at loopback line rate, and both ends
                            // parse JSON for as long as it runs. Ten of them and
                            // the socket goes, as for any other client that
                            // cannot be talked to.
                            hello_floods = hello_floods.saturating_add(1);
                            if hello_floods >= 10 {
                                close(&mut wr, 1008).await;
                                anyhow::bail!("hello loop: ten refusals in a row");
                            }
                            continue;
                        }
                        hello_floods = 0;
                        // Another game already has the mix. Checked before the
                        // join, so a refused hello cannot move the user.
                        if owner_conflict(&owner_slot(owner), generation, &origin) {
                            warn!(?origin, "game SDK refused a second game the mix");
                            send_json(
                                &mut wr,
                                &error("mix_taken", "another game is already placing people"),
                            )
                            .await?;
                            continue;
                        }
                        let game = short_name(&hello.game, "a game");
                        let resource = short_name(&hello.resource, "");
                        let may = game_may_move(app);
                        let (reply, answered_for) = on_hello(app, &hello, may).await;
                        if reply.get("code").and_then(|c| c.as_str()) == Some("player_left") {
                            parked = true;
                        }
                        // Only a game that is actually in the channel owns the
                        // mix, and only then does the panel say one is connected
                        if reply.get("state").and_then(|s| s.as_str()) == Some("ingame") {
                            // A fresh hello starts from "not holding the mic",
                            // whoever was holding it before.
                            release_transmit(app).await;
                            holding_tx = false;
                            *owner.lock().unwrap_or_else(PoisonError::into_inner) = Owner {
                                generation,
                                origin: origin.clone(),
                            };
                            hello_user_id =
                                reply.get("user_id").and_then(|v| v.as_u64()).map(|v| v as u32);
                            hello_server = answered_for.as_ref().map(|(server, _)| server.clone());
                            hello_target = answered_for;
                            if let Some(target) = hello_target.clone() {
                                let at = user_moved(app);
                                with_placed(app, |p| *p = Some((at, target)));
                            }
                            parked = false;
                            listed.clear();
                            // Start listening from *now*. The join this hello
                            // just made is itself a channel change, and its
                            // `Detached` is sitting in the queue: acting on it
                            // would drop the user id we have this instant, and
                            // the mod would get no talk pushes and "send hello
                            // first" for every `transmit` until it said hello
                            // a second time. Edges from before the hello were
                            // never this mod's to hear anyway.
                            events = app.state::<AppState>().sdk_events.subscribe();
                            own.muted = reply.get("muted").and_then(|v| v.as_bool()).unwrap_or(false);
                            own.deafened =
                                reply.get("deafened").and_then(|v| v.as_bool()).unwrap_or(false);
                            if let Ok(mut current) = app.state::<AppState>().sdk_game.lock() {
                                *current = Some(game.clone());
                            }
                            let _ = app.emit(
                                "sdk-status",
                                serde_json::json!({
                                    "connected": true,
                                    "game": game,
                                    "resource": resource,
                                    // Named so the user is told where a game
                                    // just put them, not merely that one did
                                    "channel": reply.get("channel").cloned(),
                                    // …and what they already allowed it to do
                                    // to them, in the same breath: a switch
                                    // ticked once months ago is not consent
                                    // anybody remembers giving.
                                    "beacon": reply.get("beacon").cloned(),
                                    "transmit": transmit_allowed(app),
                                }),
                            );
                        }
                        send_text(&mut wr, &reply.to_string()).await?;
                    }
                    Ok(GameMessage::Update(update)) => {
                        bad_messages = 0;
                        if owner_slot(owner).generation != generation {
                            send_json(&mut wr, &error("no_hello", "send hello first")).await?;
                            continue;
                        }
                        let now = tokio::time::Instant::now();
                        if last_update.is_some_and(|t| now.duration_since(t) < MIN_UPDATE_GAP) {
                            // Silently: a mod that overshoots the documented
                            // rate wants its updates applied, not an argument,
                            // and an error per frame is its own flood.
                            continue;
                        }
                        last_update = Some(now);
                        let hello = hello_server.as_deref().zip(hello_user_id);
                        match apply_update(app, update, hello).await {
                            Ok(ids) => listed = ids,
                            Err((mut code, reason)) => {
                                // "Say hello again" means we are not driving
                                // this channel any more, so the pushes stop
                                // here too — not when the socket finally dies.
                                if code == "rehello" {
                                    hello_user_id = None;
                                    listed.clear();
                                    // …and if the user walked away themselves,
                                    // a hello will not bring them back.
                                    if !game_may_move(app) {
                                        code = "player_left";
                                        parked = true;
                                    }
                                }
                                send_json(&mut wr, &error(code, reason)).await?;
                            }
                        }
                    }
                    Ok(GameMessage::Transmit { on }) => {
                        bad_messages = 0;
                        // Only the game that is driving this channel, only
                        // with the user's blessing, and never as a way to keep
                        // the microphone open: the hold is released when this
                        // socket loses the mix, when the user leaves the
                        // channel, when the socket closes, and after
                        // TRANSMIT_HOLD_MAX of no one re-asking for it.
                        if hello_user_id.is_none()
                            || owner_slot(owner).generation != generation
                        {
                            let reply = if !game_may_move(app) {
                                parked = true;
                                error("player_left", "the player left the channel this game joined")
                            } else {
                                error("no_hello", "send hello first")
                            };
                            send_json(&mut wr, &reply).await?;
                            continue;
                        }
                        if !transmit_allowed(app) {
                            send_json(
                                &mut wr,
                                &error(
                                    "transmit_not_allowed",
                                    "the player has not allowed a game to press their push-to-talk (Settings → Game Integration)",
                                ),
                            )
                            .await?;
                            continue;
                        }
                        let now = tokio::time::Instant::now();
                        // The microphone's actual state, not this socket's
                        // belief about it: the user may have taken their consent
                        // back under us, in which case the next `transmit: true`
                        // has to be acted on rather than skipped as a repeat.
                        let held = app.state::<AppState>().ptt_sdk.load(Ordering::Relaxed);
                        match transmit_step(on, held, last_tx, now) {
                            // Nothing to churn — but a repeated press still
                            // pushes the 60 second deadline out, which is what
                            // docs/SDK.md tells a mod to do to keep talking.
                            TxStep::Repeat => {
                                holding_tx = on;
                                if on {
                                    last_tx = Some(now);
                                }
                            }
                            TxStep::RateLimited => {}
                            TxStep::Act => {
                                last_tx = Some(now);
                                holding_tx = on;
                                let _ = crate::network::capture::sdk_set_transmit(
                                    &app.state::<AppState>(),
                                    app.clone(),
                                    on,
                                )
                                .await;
                            }
                        }
                    }
                    Ok(GameMessage::Ping) => send_text(&mut wr, r#"{"type":"pong"}"#).await?,
                    Ok(GameMessage::Bye) => {
                        // Close properly, so the mod sees a normal close instead
                        // of a dropped connection and does not treat it as a crash
                        close(&mut wr, 1000).await;
                        return Ok(());
                    }
                    Err(e) => {
                        // A `type` this build does not know is a newer mod,
                        // not a broken one: answered, never counted, so a 1.1
                        // message cannot get a 1.0 client to hang up on it.
                        if let Some(kind) = unknown_type(&text) {
                            send_json(&mut wr, &error("unknown_type", format!("unknown type {kind}")))
                                .await?;
                            continue;
                        }
                        bad_messages += 1;
                        send_json(&mut wr, &error("bad_message", e)).await?;
                        if bad_messages >= 3 {
                            anyhow::bail!("three malformed messages in a row");
                        }
                    }
                }
            }

            // Talk and mute edges, pushed as they happen
            event = events.recv() => match event {
                // We are no longer driving: the user changed channel, or the
                // integration was switched off. Everything below is gated on
                // `hello_user_id`, so clearing it here stops the pushes at the
                // moment they stop being this mod's business.
                Ok(SdkEvent::Detached) => {
                    hello_user_id = None;
                    listed.clear();
                    if !game_may_move(app) {
                        parked = true;
                    }
                    if holding_tx {
                        holding_tx = false;
                        // Only if the microphone is still ours to let go of:
                        // see `releases_transmit`.
                        if releases_transmit(owner_slot(owner).generation, generation) {
                            release_transmit(app).await;
                        }
                    }
                }
                Ok(ev) => {
                    // The user is back, by their own hand, where this game had
                    // them: tell it, so its `hello` can arm it again.
                    if parked
                        && matches!(ev, SdkEvent::Moved)
                        && owner_slot(owner).generation == generation
                    {
                        // A socket that never placed the user watches where
                        // another one did
                        let target = hello_target
                            .clone()
                            .or_else(|| with_placed(app, |p| p.as_ref().map(|(_, t)| t.clone())));
                        if let Some(target) = &target {
                            if back_in(app, target).await {
                                parked = false;
                                send_json(
                                    &mut wr,
                                    &serde_json::json!({"type": "state", "state": "returned"}),
                                )
                                .await?;
                            }
                        }
                    }
                    // Losing the mix to another socket ends the pushes too
                    if hello_user_id.is_some() && owner_slot(owner).generation != generation {
                        hello_user_id = None;
                        listed.clear();
                        // Dropped, never released: the socket that took the mix
                        // may be holding the microphone itself by now, and this
                        // one letting go would cut it off mid-word.
                        holding_tx = false;
                    }
                    if let Some(msg) = event_message(&ev, hello_user_id, &mut own, &listed) {
                        send_text(&mut wr, &msg).await?;
                    }
                }
                // Missed a burst of edges: the next one re-syncs the mod. A
                // missed `Detached` could have left a held microphone with no
                // one to let go of it, so a hold ends here, and the mod is told
                // as at the 60 s cap: a key still down says so again (S-035).
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    if holding_tx {
                        holding_tx = false;
                        if releases_transmit(owner_slot(owner).generation, generation) {
                            release_transmit(app).await;
                        }
                        send_json(
                            &mut wr,
                            &error(
                                "transmit_expired",
                                "push-to-talk released — send transmit again to keep talking",
                            ),
                        )
                        .await?;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {}
            },

            // A held radio key that nobody re-asserts. A mod that crashes
            // mid-transmission, or believes a key is still down, must not be
            // able to leave a microphone open indefinitely.
            _ = tokio::time::sleep_until(
                last_tx.unwrap_or_else(tokio::time::Instant::now) + TRANSMIT_HOLD_MAX,
            ), if holding_tx => {
                holding_tx = false;
                if releases_transmit(owner_slot(owner).generation, generation) {
                    release_transmit(app).await;
                }
                send_json(
                    &mut wr,
                    &error(
                        "transmit_expired",
                        "push-to-talk released after 60s — send transmit again to keep talking",
                    ),
                )
                .await?;
            }
        }
    }
}

/// Mute, deafen and speaking as one socket last heard them.
#[derive(Debug, Default, Clone, Copy)]
struct Own {
    muted: bool,
    deafened: bool,
    speaking: bool,
}

/// The push message for one event, or `None` when this socket has no game
/// behind it yet (no `hello`) or the event is not the mod's business.
///
/// `listed` is the set of players the mod placed in its last update. Somebody
/// else's edge only goes out if they are in it: a mod is told about the people
/// it already knows about, never handed the rest of the channel. Without that
/// the socket is a live directory of who is in the room with the user and when
/// each of them speaks — which a mod has no other way to learn, and no reason
/// to. Our own edges always go out; they are about the user, to their own game.
fn event_message(
    ev: &SdkEvent,
    own_id: Option<u32>,
    own: &mut Own,
    listed: &std::collections::HashSet<u32>,
) -> Option<String> {
    let own_id = own_id?;
    let me = |own: &Own| {
        serde_json::json!({
            "type": "self",
            "muted": own.muted,
            "deafened": own.deafened,
            "speaking": own.speaking,
        })
    };
    let about = |user_id: u32| listed.contains(&user_id);
    let msg = match *ev {
        SdkEvent::Talk { user_id, speaking } if user_id == own_id => {
            own.speaking = speaking;
            me(own)
        }
        SdkEvent::Talk { user_id, speaking } if about(user_id) => {
            serde_json::json!({"type": "talk", "user_id": user_id, "speaking": speaking})
        }
        SdkEvent::Muted { user_id, muted } if user_id == own_id => {
            own.muted = muted;
            me(own)
        }
        SdkEvent::Muted { user_id, muted } if about(user_id) => {
            serde_json::json!({"type": "user", "user_id": user_id, "muted": muted})
        }
        SdkEvent::Deafened { user_id, deafened } if user_id == own_id => {
            own.deafened = deafened;
            me(own)
        }
        SdkEvent::Deafened { user_id, deafened } if about(user_id) => {
            serde_json::json!({"type": "user", "user_id": user_id, "deafened": deafened})
        }
        // The channel's positional mode changed under the mod. Sent as a
        // partial `state`, because this is a sync function with no connection
        // to build the whole one from — `proximity` is the field that moved.
        SdkEvent::Proximity { mode } => serde_json::json!({
            "type": "state",
            "state": "ingame",
            "proximity": mode,
        }),
        // Somebody the mod did not place; consumed by the `hello` that is
        // waiting for its join; or handled by the caller.
        _ => return None,
    };
    Some(msg.to_string())
}

/// Has the user allowed a game to press their push-to-talk? Read fresh every
/// time, so unticking the box in Settings stops the next frame rather than the
/// next connection.
fn transmit_allowed(app: &tauri::AppHandle) -> bool {
    let state = app.state::<AppState>();
    let config = state.config();
    config.sdk_transmit_allowed
}

/// Let go of the microphone on this socket's behalf, if it was holding it.
async fn release_transmit(app: &tauri::AppHandle) {
    let _ = crate::network::capture::sdk_set_transmit(&app.state::<AppState>(), app.clone(), false)
        .await;
}

/// Answer a `hello`: report who and where we are, and join the named channel.
/// Also returns the server and channel it answered for, when the game is now in
/// its channel there: the identity every later `update` is checked against.
///
/// `may_move` is false once the user has moved themselves since this socket's
/// last `hello` ([`may_move`]): the hello then works only if they are already
/// back in that channel.
async fn on_hello(
    app: &tauri::AppHandle,
    hello: &Hello,
    may_move: bool,
) -> (serde_json::Value, Option<(String, u32)>) {
    if hello.sdk != 1 {
        let reason = format!("unsupported SDK version {}", hello.sdk);
        return (error("sdk_version", reason), None);
    }
    // Beacon mode is the one thing a game can ask for that puts something on
    // the wire, so the user has to have said yes to it first. Checked before
    // the server, so the answer says nothing about where the user is.
    let beacon_allowed = app.state::<AppState>().config().sdk_beacon_allowed;
    let beacon = match beacon_mode(hello.mode.as_deref(), beacon_allowed) {
        Ok(b) => b,
        Err(reason) if hello.mode.as_deref() == Some("beacon") => {
            return (error("beacon_not_allowed", reason), None)
        }
        Err(reason) => return (error("bad_mode", reason), None),
    };

    let state = app.state::<AppState>();
    let conns = state.connections.read().await;
    if conns.is_empty() {
        return (state_message("disconnected", None, None), None);
    }

    // A mod that thinks we are on another server must not drive our audio: it
    // would place people using coordinates from a different game session. The
    // field is required, so a mod cannot skip the check by leaving it out.
    //
    // Every refusal from here to the join is the same `wrong_server`, with
    // **no** connection in it. These are the replies an origin that has never
    // been near this server can provoke, and any difference between them is an
    // oracle: which servers the player is on, which channels exist there. A
    // probe now needs server *and* channel right at once. The reason goes to
    // the player, who is the one who can act on it.
    let voice_id = state.voice_id();
    let picked = hello.server.as_deref().and_then(|expected| {
        pick_server(
            expected,
            conns.keys().map(String::as_str),
            voice_id.as_deref(),
        )
    });
    let Some(connection) = picked.and_then(|id| conns.get(id)) else {
        let server = short_name(hello.server.as_deref().unwrap_or(""), "no server");
        return refuse(app, hello, format!("VoIPC is not on {server}"));
    };

    // Naming the channel is required. Without it a mod armed itself on
    // whichever channel the user happened to be in — including a private,
    // non-positional one, where the room view shows no "a game is placing
    // people" banner and yet every voice can still be given an effect.
    let Some(wanted) = hello.channel.as_deref().filter(|n| !n.is_empty()) else {
        return refuse(app, hello, "its hello named no channel".into());
    };
    let channel = connection
        .channels
        .lock()
        .ok()
        .and_then(|list| list.iter().find(|c| c.name == wanted).cloned());
    let Some(channel) = channel else {
        let wanted = short_name(wanted, "");
        return refuse(app, hello, format!("there is no channel named {wanted}"));
    };
    // 18+ is the user's own word, given in the app once per server; a game
    // cannot give it for them.
    if channel.nsfw && !nsfw_consented(&state.config().ui_prefs, &connection.server_address) {
        let wanted = short_name(wanted, "");
        return refuse(
            app,
            hello,
            format!("{wanted} is marked 18+: join it once in the app first"),
        );
    }

    // Everything needed after the guard is dropped: a stalled control stream
    // would otherwise park this task inside the lock, and the next
    // connect/disconnect would wait behind a game.
    let server = connection.server_address.clone();
    let tcp_tx = connection.tcp_tx.clone();
    let current_channel = connection.current_channel_id.clone();
    let is_voice = connection.is_voice.clone();
    let voice_asked_at = connection.voice_asked_at.clone();
    let user_id = connection.user_id;
    let (channel_id, name) = (channel.channel_id, channel.name);
    // Subscribed before the join is sent, so its refusal cannot be missed
    let mut events = state.sdk_events.subscribe();
    drop(conns);

    // Wait for the join before claiming to be ingame. Arming the SDK on a
    // join that never happened would leave distance culling on with nobody
    // driving it, i.e. everyone silent. Joined means voice is here as well:
    // the channel id is swapped a moment before voice moves over, and an
    // update in between would find the call still on the old server.
    let joined = || {
        current_channel.load(Ordering::Relaxed) == channel_id && is_voice.load(Ordering::Relaxed)
    };
    if !may_move && !joined() {
        return (
            error(
                "player_left",
                "the player left the channel this game joined",
            ),
            None,
        );
    }
    if current_channel.load(Ordering::Relaxed) != channel_id {
        // The user allowed games to do this (Game Integration is opt-in),
        // so the seat counts as asked for
        crate::network::ask_voice(&voice_asked_at);
        let _ = crate::network::send_tcp_message(
            &tcp_tx,
            &voipc_protocol::messages::ClientMessage::JoinChannel {
                channel_id,
                password: hello.password.clone(),
            },
        )
        .await;
    }
    let deadline = tokio::time::Instant::now() + JOIN_TIMEOUT;
    while !joined() {
        if tokio::time::Instant::now() >= deadline {
            return (
                error("join_failed", format!("could not join {name}: timed out")),
                None,
            );
        }
        tokio::select! {
            // The channel id is swapped when the server's UserList
            // arrives, so a short poll is all this needs
            _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
            event = events.recv() => {
                // Only this server's refusal is about this join
                if let Ok(SdkEvent::ChannelError { server: from, reason }) = event {
                    if from == server {
                        let reason = format!("could not join {name}: {reason}");
                        return (error("join_failed", reason), None);
                    }
                }
            }
        }
    }

    // In the channel: from here on the game owns the positions. The connection
    // may have been replaced while we waited, so check it is still ours — the
    // same server, and the same session on it.
    let conns = state.connections.read().await;
    let Some(connection) = conns.get(&server).filter(|c| c.user_id == user_id) else {
        return (state_message("disconnected", None, None), None);
    };
    if let Ok(mut spatial) = connection.spatial.lock() {
        spatial.clear_positions();
        spatial.sdk_channel = Some(connection.current_channel_id.load(Ordering::Relaxed));
        if beacon {
            // The mod can only see its own player, so nobody is culled and the
            // peers place themselves: this is the user's own *Sync my
            // position*, switched on by a game they allowed to do it. Their
            // own setting is remembered, and handed back when the game goes.
            spatial.sdk_active = false;
            spatial.user_sync = spatial.sync;
            spatial.beacon = true;
            spatial.sync = true;
        } else {
            spatial.sdk_active = true;
            spatial.sync = false;
        }
    }
    let mut msg = state_message("ingame", Some(connection), Some(name));
    // Confirms which mode the mod actually got — it asked, the user's settings
    // answered — and is what the toast reads to tell them what they allowed.
    msg["beacon"] = beacon.into();
    (msg, Some((server, channel_id)))
}

/// The one answer to a `hello` that names a server or channel we will not
/// join (see `on_hello`). The detail goes to the log and to the player.
fn refuse(
    app: &tauri::AppHandle,
    hello: &Hello,
    detail: String,
) -> (serde_json::Value, Option<(String, u32)>) {
    let game = short_name(&hello.game, "a game");
    let resource = short_name(&hello.resource, "");
    info!(game, resource, "game SDK refused a hello: {detail}");
    let _ = app.emit(
        "sdk-status",
        serde_json::json!({"refused": detail, "game": game, "resource": resource}),
    );
    (state_message("wrong_server", None, None), None)
}

/// An error frame. `code` is the stable part a mod matches on (the table in
/// docs/SDK.md); `reason` is for people and may change.
fn error(code: &str, reason: impl std::fmt::Display) -> serde_json::Value {
    serde_json::json!({"type": "error", "code": code, "reason": reason.to_string()})
}

/// The `type` of a JSON object this build has no message for, if that is
/// what failed to parse.
fn unknown_type(text: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let kind = value.get("type")?.as_str()?;
    let known = ["hello", "update", "transmit", "ping", "bye"];
    (!known.contains(&kind)).then(|| short_name(kind, "?"))
}

/// The user's voice-move counter (`AppState::user_moved`).
fn user_moved(app: &tauri::AppHandle) -> u64 {
    app.state::<AppState>().user_moved.load(Ordering::Relaxed)
}

/// `AppState::sdk_placed`, under its lock.
fn with_placed<R>(
    app: &tauri::AppHandle,
    f: impl FnOnce(&mut Option<(u64, (String, u32))>) -> R,
) -> R {
    let state = app.state::<AppState>();
    let mut slot = state
        .sdk_placed
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    f(&mut slot)
}

/// May a game move the user now? Not once they have moved themselves since a
/// game last placed them, whichever socket that was (S-030).
fn game_may_move(app: &tauri::AppHandle) -> bool {
    let placed = with_placed(app, |p| p.as_ref().map(|(at, _)| *at));
    may_move(placed, user_moved(app))
}

/// Is the user in this channel on this server, with voice there?
async fn back_in(app: &tauri::AppHandle, (server, channel_id): &(String, u32)) -> bool {
    let state = app.state::<AppState>();
    let conns = state.connections.read().await;
    conns.get(server).is_some_and(|c| {
        c.current_channel_id.load(Ordering::Relaxed) == *channel_id
            && c.is_voice.load(Ordering::Relaxed)
    })
}

/// Apply one bulk update. Players the game leaves out are silent — that is how
/// SaltyChat and YACA cull by distance, and scripts rely on it.
///
/// Returns the ids the mod just placed, which is both what it may be told
/// about (see [`event_message`]) and what the UI greys out: a game silences
/// people by leaving them out, and the user is entitled to see that happening.
async fn apply_update(
    app: &tauri::AppHandle,
    update: Update,
    hello: Option<(&str, u32)>,
) -> Result<std::collections::HashSet<u32>, (&'static str, String)> {
    let state = app.state::<AppState>();
    let conns = state.connections.read().await;
    // The call is what a game places people in; a server we merely have open
    // has nobody to place.
    let connection = crate::app_state::voice(&state, &conns)
        .map_err(|_| ("not_in_voice", "not in a voice channel".to_string()))?;

    // The server issues fresh user ids on every connection: after a VoIPC
    // reconnect the mod's ids name nobody, and applying them would cull every
    // speaker out of the mix in silence. Tell the mod to say hello again. The
    // same for a call that moved to another server, where they name strangers.
    if let Some((server, id)) = hello {
        if server != connection.server_address {
            return Err((
                "rehello",
                "voice moved to another server — send hello again".into(),
            ));
        }
        if id != connection.user_id {
            return Err((
                "rehello",
                "reconnected to the server — send hello again".into(),
            ));
        }
    }

    let here = connection.current_channel_id.load(Ordering::Relaxed);
    // The lock is held for exactly this block: everything below it talks to
    // the network, and the mixer needs this mutex every 20 ms.
    let (audible, changed) = {
        let mut spatial = connection
            .spatial
            .lock()
            .unwrap_or_else(PoisonError::into_inner);

        // We left the channel the game said hello for (the user switched, or an
        // admin moved us). Its player ids mean nothing here, and applying them
        // would cull everyone in the new channel to silence.
        if spatial.sdk_channel != Some(here) {
            spatial.sdk_active = false;
            spatial.clear_positions();
            return Err((
                "rehello",
                "left the channel this game joined — send hello again".into(),
            ));
        }

        // Updates arrive 4-10 times a second; each one is glided over the gap to
        // the previous, so the mix does not step at the mod's tick rate.
        let now = std::time::Instant::now();
        let over = spatial
            .last_update
            .map_or(std::time::Duration::from_millis(100), |t| {
                now.duration_since(t)
            })
            .clamp(MIN_GLIDE, MAX_GLIDE);
        spatial.last_update = Some(now);

        if let Some(own) = update.own {
            if !own.pos.iter().all(|c| c.is_finite()) {
                return Err(("bad_update", "self position must be finite".into()));
            }
            let target = Listener {
                pos: own.pos,
                fwd: facing(own.fwd, own.yaw),
            };
            let motion = match spatial.listener_motion {
                Some(prev) => Motion {
                    fwd: Some((prev.fwd_at(now), target.fwd)),
                    ..Motion::glide(&prev, target.pos, over, now)
                },
                None => Motion {
                    fwd: Some((target.fwd, target.fwd)),
                    ..Motion::snap(target.pos, now)
                },
            };
            spatial.listener = target;
            spatial.listener_motion = Some(motion);
            // The room the listener is standing in. Kept apart from the user's own
            // pair, so closing the game hands their settings straight back.
            let (underwater, reverb) = reverb_water_from(&own);
            spatial.sdk_underwater = underwater;
            spatial.sdk_reverb = reverb;
        }

        // In beacon mode the mod knows only where its own player is; the other
        // members place themselves over the encrypted position packets. Anything
        // it does send about them is ignored rather than half-applied, because
        // half-applying it would cull everybody it could not see.
        if spatial.beacon {
            spatial.dirty = true;
            return Ok(std::collections::HashSet::new());
        }

        let placed = sources_from(update.players, &spatial.motion, over, now)
            .map_err(|reason| ("bad_update", reason))?;
        let audible = placed.audible();
        let was: std::collections::HashSet<u32> = spatial
            .sources
            .keys()
            .chain(spatial.layers.keys())
            .copied()
            .collect();
        let changed = was != audible;
        // All replaced wholesale, so a culled player leaves no glide behind
        spatial.sources = placed.sources;
        spatial.layers = placed.layers;
        spatial.motion = placed.motion;
        spatial.sdk_active = true;
        (audible, changed)
    };

    // Who the game is letting the user hear, for the member list and the
    // mixer. On the change only — this runs up to 20 times a second.
    if changed {
        let mut ids: Vec<u32> = audible.iter().copied().collect();
        ids.sort_unstable();
        let _ = app.emit("sdk-audible", serde_json::json!({ "ids": ids }));
        // And, in a channel that says it is routed, to the relay: it can then
        // stop forwarding the rest, which is what keeps a busy map from
        // sending every listener every talker. Only there — everywhere else
        // the server is told nothing about who hears whom, and a channel has
        // to say so before we volunteer it. See `routing.rs` on the server.
        if channel_is_routed(connection, here) {
            let _ = crate::network::send_tcp_message(
                &connection.tcp_tx,
                &voipc_protocol::messages::ClientMessage::SetAudioFilter { allow: Some(ids) },
            )
            .await;
        }
    }
    Ok(audible)
}

/// Does this channel ask the relay to forward voice selectively?
fn channel_is_routed(connection: &crate::app_state::ActiveConnection, channel_id: u32) -> bool {
    connection
        .channels
        .lock()
        .ok()
        .is_some_and(|list| list.iter().any(|c| c.channel_id == channel_id && c.routed))
}

/// Stop asking the relay to cull for us. Sent whenever the game stops driving
/// — it left, the user changed channel, the integration was switched off — so
/// the escape hatch is always "turn the game off and hear everyone again",
/// never "hope the relay forgets".
async fn clear_audio_filter(connection: &crate::app_state::ActiveConnection) {
    let _ = crate::network::send_tcp_message(
        &connection.tcp_tx,
        &voipc_protocol::messages::ClientMessage::SetAudioFilter { allow: None },
    )
    .await;
}

/// The game is gone: hand the mix back to the plain per-user volumes. Waits
/// for the lock — a `try_read` that loses a race with connect/disconnect would
/// leave SDK culling armed with no game, i.e. everyone silent.
async fn clear_sdk_positions(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    let conns = state.connections.read().await;
    if let Ok(connection) = crate::app_state::voice(&state, &conns) {
        {
            let mut spatial = connection
                .spatial
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            spatial.sdk_active = false;
            spatial.clear_positions();
        }
        clear_audio_filter(connection).await;
    }
    let _ = app.emit(
        "sdk-audible",
        serde_json::json!({ "ids": serde_json::Value::Null }),
    );
}

fn state_message(
    state: &str,
    connection: Option<&crate::app_state::ActiveConnection>,
    channel: Option<String>,
) -> serde_json::Value {
    let mut msg = serde_json::json!({
        "type": "state",
        "state": state,
        "version": env!("CARGO_PKG_VERSION"),
        "sdk": 1,
        "capabilities": capabilities(),
        "modes": modes(),
    });
    if let Some(c) = connection {
        // What the user will actually hear, not what the channel is set to:
        // with *Hear people where they stand* off, nothing is placed, and a
        // mod reading "3d" here would blame itself for a mix that never moves.
        let proximity = c
            .spatial
            .lock()
            .map(|s| s.proximity_for_sdk())
            .unwrap_or(ProximityMode::Off);
        msg["user_id"] = c.user_id.into();
        msg["username"] = c.username.clone().into();
        msg["muted"] = c.is_muted.load(Ordering::Relaxed).into();
        msg["deafened"] = c.is_deafened.load(Ordering::Relaxed).into();
        msg["proximity"] = serde_json::to_value(proximity).unwrap_or(serde_json::Value::Null);
        if let Some(name) = channel {
            msg["channel"] = name.into();
        }
    }
    msg
}

// ── WebSocket (the subset a game's web view speaks) ──────────────────────

// bernd: text frames, no fragmentation, no extensions — a NUI page sends
// one small JSON object per frame. The framing is voipc_protocol::ws, which
// the TCP fallback shares; tokio-tungstenite if a client ever needs more.

/// Read and answer the upgrade request.
///
/// Returns whatever arrived after the header block — a client may pipeline its
/// first frame behind the request, and those bytes used to be dropped on the
/// floor; browsers wait for the 101, a hand-rolled client need not — plus the
/// `Origin` the browser stamped on it. The page cannot forge that header, so
/// it is the one thing that tells two resources in the same game runtime apart.
async fn handshake(
    stream: &mut TcpStream,
    extra_origins: &[String],
    per_origin: &OriginCounts,
) -> anyhow::Result<(Vec<u8>, Option<String>, OriginSlot)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let end = loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            anyhow::bail!("client closed during handshake");
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = ws::find_header_end(&buf) {
            break end;
        }
        if buf.len() > MAX_HANDSHAKE {
            anyhow::bail!("handshake too large");
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let leftover = buf.split_off(end);

    let upgrade = match ws::parse_upgrade(&head) {
        Ok(u) => u,
        Err(status) => {
            reject(stream, status).await;
            anyhow::bail!("bad upgrade request: {status}");
        }
    };

    // Any web page can open a WebSocket to loopback, so only the game
    // runtimes' own origins (plus whatever the user allowed) get through.
    // A request without an Origin is a native client (a plugin, curl), which
    // the documented trust model already allows: see docs/SDK.md.
    if let Some(origin) = upgrade.origin.as_deref() {
        if !origin_allowed(origin, extra_origins) {
            reject(stream, "403 Forbidden").await;
            warn!(
                origin,
                "game SDK rejected a connection from an unknown origin"
            );
            anyhow::bail!("origin not allowed: {origin}");
        }
    }

    // Before the 101, so a page hoarding sockets is answered with a status line
    // rather than an open WebSocket it can keep alive with `ping`.
    let Some(slot) = take_origin_slot(per_origin, &upgrade.origin) else {
        reject(stream, "503 Service Unavailable").await;
        warn!(
            origin = ?upgrade.origin,
            "game SDK refused a socket: this origin already holds {MAX_PER_ORIGIN}"
        );
        anyhow::bail!("origin already holds {MAX_PER_ORIGIN} sockets");
    };

    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {}\r\n\r\n",
        crate::transport::accept_key(&upgrade.key)
    );
    stream.write_all(response.as_bytes()).await?;
    Ok((leftover, upgrade.origin, slot))
}

/// Answer an upgrade we will not perform, then let the caller hang up.
async fn reject(stream: &mut TcpStream, status: &str) {
    let _ = stream
        .write_all(
            format!(
                "HTTP/1.1 {status}\r\nSec-WebSocket-Version: 13\r\n\
                 Content-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await;
}

/// Reads one frame. `Ok(None)` means the peer closed.
async fn read_frame<R: tokio::io::AsyncRead + Unpin>(
    rd: &mut R,
    buf: &mut Vec<u8>,
) -> anyhow::Result<Option<Frame>> {
    loop {
        if let Some((frame, used)) = parse_frame(buf)? {
            buf.drain(..used);
            return Ok(match frame {
                Frame::Close => None,
                other => Some(other),
            });
        }
        let mut chunk = [0u8; 4096];
        let n = rd.read(&mut chunk).await?;
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            anyhow::bail!("connection closed mid-frame");
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

async fn send_json<W: tokio::io::AsyncWrite + Unpin>(
    stream: &mut W,
    msg: &serde_json::Value,
) -> anyhow::Result<()> {
    send_text(stream, &msg.to_string()).await
}

async fn send_text<W: tokio::io::AsyncWrite + Unpin>(
    stream: &mut W,
    text: &str,
) -> anyhow::Result<()> {
    write_frame(stream, 0x1, text.as_bytes()).await
}

/// Close with an RFC 6455 status code (1000 normal, 1001 idle, 1002 protocol).
async fn close<W: tokio::io::AsyncWrite + Unpin>(stream: &mut W, code: u16) {
    let _ = write_frame(stream, 0x8, &code.to_be_bytes()).await;
}

async fn write_frame<W: tokio::io::AsyncWrite + Unpin>(
    stream: &mut W,
    opcode: u8,
    payload: &[u8],
) -> anyhow::Result<()> {
    let mut frame = Vec::with_capacity(payload.len() + 10);
    // Server frames are never masked
    ws::encode_frame(&mut frame, opcode, &[payload], None);
    // One that stops reading would else stand `serve` still for ever, and with it the end of a
    // held push-to-talk, the idle limit and the word that the player moved on
    tokio::time::timeout(WRITE_TIMEOUT, stream.write_all(&frame))
        .await
        .map_err(|_| anyhow::anyhow!("the game read nothing for {WRITE_TIMEOUT:?}"))??;
    Ok(())
}

/// Whether the user said yes to this server's 18+ channels (channel-ui.ts
/// `hasNsfwConsent`: the server key is `host:port`, an IPv6 host unbracketed).
fn nsfw_consented(ui_prefs: &serde_json::Value, server: &str) -> bool {
    let key = server.replacen('[', "", 1).replacen("]:", ":", 1);
    ui_prefs["nsfw_ok"]
        .as_array()
        .is_some_and(|ok| ok.iter().any(|v| v.as_str() == Some(key.as_str())))
}

#[cfg(test)]
mod tests;
