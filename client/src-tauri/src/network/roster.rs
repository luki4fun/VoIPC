//! Who is where, as the relay says it: channels made, changed and gone, who joined, left or
//! changed, and our own seat; and the page's commands about channels, the lobby, profiles and
//! invites (the browser's commands/channels.ts).

use super::*;
use crate::app_state::{conn, AppState};
use crate::network;
use std::sync::PoisonError;
use tauri::State;
use voipc_protocol::messages::ClientMessage;
use voipc_protocol::types::ChannelId;
use voipc_protocol::types::ChannelInfo;
use voipc_protocol::types::ProximityMode;
use voipc_protocol::types::Restriction;
use voipc_protocol::types::UserId;
use voipc_protocol::types::UserInfo;

/// `ServerMessage::Restrictions`.
pub(super) fn on_restrictions(cx: &ConnCtx, list: Vec<Restriction>) {
    let app_handle = &cx.app;
    let signal = &cx.signal;
    let own_user_id = cx.own_user_id;
    let server: &str = &cx.server;
    if let Some(own) = list.iter().find(|row| row.user_id == own_user_id) {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        sig.direct_held = own.direct;
    }
    emit_server(
        app_handle,
        server,
        "restrictions",
        serde_json::json!({ "list": list }),
    );
}

/// `ServerMessage::ChannelList`.
pub(super) async fn on_channel_list(cx: &ConnCtx, channels: Vec<ChannelInfo>) {
    let app_handle = &cx.app;
    let channel_id_store = &cx.channel_id;
    let spatial = &cx.spatial;
    let channels_snapshot = &cx.channels;
    let is_voice = &cx.is_voice;
    let gk = &cx.gk;
    let server: &str = &cx.server;
    set_channels(channels_snapshot, channels.clone());
    apply_channel_proximity(
        spatial,
        channels_snapshot,
        channel_id_store.load(Ordering::Relaxed),
        app_handle,
        server,
        is_voice,
    );
    emit_server(app_handle, server, "channel-list", &channels);
    crate::gk_net::channels_changed(gk).await;
}

/// `ServerMessage::ChannelListMore`.
pub(super) async fn on_channel_list_more(cx: &ConnCtx, channels: Vec<ChannelInfo>, more: bool) {
    let app_handle = &cx.app;
    let channel_id_store = &cx.channel_id;
    let signal = &cx.signal;
    let spatial = &cx.spatial;
    let channels_snapshot = &cx.channels;
    let is_voice = &cx.is_voice;
    let gk = &cx.gk;
    let server: &str = &cx.server;
    let whole = signal
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .channel_parts
        .take(channels, more);
    if let Some(whole) = whole {
        set_channels(channels_snapshot, whole.clone());
        apply_channel_proximity(
            spatial,
            channels_snapshot,
            channel_id_store.load(Ordering::Relaxed),
            app_handle,
            server,
            is_voice,
        );
        emit_server(app_handle, server, "channel-list", &whole);
        crate::gk_net::channels_changed(gk).await;
    }
}

/// `ServerMessage::UserList`.
pub(super) async fn on_user_list(cx: &ConnCtx, channel_id: ChannelId, users: Vec<UserInfo>) {
    let app_handle = &cx.app;
    let media_key = &cx.media_key;
    let channel_id_store = &cx.channel_id;
    let signal = &cx.signal;
    let tcp_tx = &cx.tcp_tx;
    let screen_share_active = &cx.screen.active;
    let watching_user_id_shared = &cx.screen.watching_user_id;
    let spatial = &cx.spatial;
    let channels_snapshot = &cx.channels;
    let is_voice = &cx.is_voice;
    let transmitting = &cx.transmitting;
    let gk = &cx.gk;
    let own_user_id = cx.own_user_id;
    let server: &str = &cx.server;
    let voice_asked_at: &VoiceAsks = &cx.voice_asked_at;
    let account = cx.account.as_deref();
    let live = cx.tcp_tx.proto() >= LIVE_PATH_SINCE;
    // In a channel with a log: keep it (with cloud copies on), and
    // read what it kept since last time.
    if let Some(link) = account {
        let log = channels_snapshot
            .lock()
            .ok()
            .and_then(|c| {
                c.iter()
                    .find(|ch| ch.channel_id == channel_id)
                    .map(|ch| ch.log.clone())
            })
            .unwrap_or_default();
        if !log.is_empty() {
            let a = link.session().enter(&log);
            crate::account::run(app_handle, server, tcp_tx, a).await;
        }
    }
    // A text channel is a subscription: it does not move us, so none
    // of the channel-change teardown below applies — no media key, no
    // room, no screen share, and the channel we stand in is untouched.
    if is_text_channel(channels_snapshot, channel_id) {
        // On the live path no key work starts from a list: only who it names, and
        // only so it can be drawn.
        if live {
            emit_server(
                app_handle,
                server,
                "user-list",
                serde_json::json!({"channel_id": channel_id, "users": users}),
            );
            return;
        }
        let newly = {
            let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
            let newly = sig.channels.join_text(channel_id);
            // Who a sender key may go to here, and who one may come
            // from (send_sender_key and handle_sender_key_received
            // both ask).
            sig.channels
                .set_members(channel_id, users.iter().map(|u| u.user_id));
            if newly {
                let SignalState {
                    stores, channels, ..
                } = &mut *sig;
                channels.reset_channel(stores.as_mut(), own_user_id, channel_id);
                let sources = history_sources_of(&users, own_user_id);
                sig.channels.want_history_from(channel_id, sources);
            }
            newly
        };
        if newly {
            info!(channel_id, members = users.len(), "joined text channel");
        }

        request_prekey_bundles_for_users(&users, own_user_id, signal, tcp_tx).await;

        // A voice channel gets its sender keys through the join dance:
        // everyone already there reciprocates when the newcomer's key
        // arrives. Here nobody moved, so the subscriber keys up with
        // the members it already holds a session with.
        let established: Vec<u32> = {
            let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
            users
                .iter()
                .map(|u| u.user_id)
                .filter(|uid| *uid != own_user_id && sig.established_sessions.contains(uid))
                .collect()
        };
        for uid in established {
            distribute_sender_key_to_user(channel_id, uid, own_user_id, signal, media_key, tcp_tx)
                .await;
        }

        emit_server(
            app_handle,
            server,
            "user-list",
            serde_json::json!({"channel_id": channel_id, "users": users}),
        );
        return;
    }

    // A voice seat we did not ask this server for is refused, before
    // anything here changes. Taking voice ends the call on whichever
    // server had it and opens the microphone into this room — whose
    // members, and so whose media key, the server chooses. An honest
    // server only seats us where we asked (a join, a created channel,
    // an accepted invite, a game's hello), the one that carries our
    // voice too (`seat_wants_ask`).
    let holds_voice = is_voice.load(Ordering::Relaxed);
    if seat_wants_ask(
        channel_id,
        channel_id_store.load(Ordering::Relaxed),
        holds_voice,
    ) && !take_voice_ask(voice_asked_at)
    {
        warn!(
            server,
            channel_id, "server seated us in a voice channel we did not join; leaving it"
        );
        // The call it moved: the microphone closes here, not when the
        // relay answers the leave below (dive 6 F7, as F10's leave), in
        // the order a capture start takes its locks, so one already on
        // its way is closed too (review F7-R2)
        if holds_voice {
            leave_voice_now(&app_handle.state::<AppState>(), app_handle, server).await;
            leave_voice(app_handle, server, is_voice, transmitting).await;
        }
        let _ = send_tcp_message(
            tcp_tx,
            &ClientMessage::JoinChannel {
                channel_id: 0,
                password: None,
            },
        )
        .await;
        emit_server(
            app_handle,
            server,
            "channel-error",
            serde_json::json!({
                "reason": "The server put you in a voice channel you did not join — you were taken out of it again"
            }),
        );
        return;
    }

    // Update the Rust-side channel tracking so commands (PTT, chat, etc.)
    // know which channel we're in. This handles the moves the server
    // makes for us: the ones we asked for above (create_channel
    // auto-join, invites), and a kick to the lobby
    let old_ch = channel_id_store.swap(channel_id, Ordering::Relaxed);
    {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        // The room we left is not ours to key any more: its roster,
        // the record of who holds our chain there and the chain itself
        // all go, exactly as walking out of a text channel does. (The
        // roster alone used to go, which left a pending rotation and a
        // usable chain behind for a room we were no longer in.)
        if old_ch != channel_id {
            let SignalState {
                stores, channels, ..
            } = &mut *sig;
            channels.forget_channel(stores.as_mut(), own_user_id, old_ch);
        }
        sig.channels
            .set_members(channel_id, users.iter().map(|u| u.user_id));
    }
    if old_ch != channel_id {
        // Clear media key — the new channel's key comes from an
        // existing member over Signal, or we generate one if alone
        // (see below, after the user list is known)
        {
            let mut mk = media_key.lock().unwrap_or_else(PoisonError::into_inner);
            mk.clear();
        }
        // Reset sender key state for the new channel
        let sources = {
            let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
            let SignalState {
                stores, channels, ..
            } = &mut *sig;
            channels.reset_channel(stores.as_mut(), own_user_id, channel_id);
            // Ask the members who share (`ask_room_history`)
            let anonymous = channels_snapshot.lock().is_ok_and(|list| {
                list.iter()
                    .any(|c| c.channel_id == channel_id && c.anonymous)
            });
            if anonymous {
                HashSet::new()
            } else {
                history_sources_of(&users, own_user_id)
            }
        };
        ask_room_history(signal, tcp_tx, channel_id, sources).await;
        info!(old_ch, channel_id, "channel changed via UserList");
        crate::gk_net::room_changed(gk, old_ch, channel_id).await;

        // Stop screen share and watching on channel change
        if screen_share_active.swap(false, Ordering::Relaxed) {
            // Was sharing — tell server to stop
            let _ = send_tcp_message(tcp_tx, &ClientMessage::StopScreenShare).await;
            emit_server(app_handle, server, "screen-share-force-stopped", ());
            info!("screen share force-stopped due to channel change");
        }
        if watching_user_id_shared.swap(0, Ordering::Relaxed) != 0 {
            let _ = send_tcp_message(tcp_tx, &ClientMessage::StopWatchingScreenShare).await;
            emit_server(app_handle, server, "screen-share-force-stopped", ());
        }
        // So did the cameras we watched: the new room's come with its own `CameraStarted`
        cx.cameras.forget();
        // And whose media did not open there
        cx.key_health.forget();
        // And our camera: its device closes, never on again by itself (privacy rules 1, 3)
        cx.camera.stop(true);

        // Voice follows the latest voice channel any server confirms.
        // Before `on_channel_changed`, so what that tells a game comes
        // from the connection that has voice by then.
        if channel_id != 0 {
            claim_voice(app_handle, server, is_voice).await;
        } else {
            leave_voice(app_handle, server, is_voice, transmitting).await;
        }

        // The room belongs to the channel we just left; the new
        // channel's mode is what the mixer renders from here on.
        // This is the only place a join reaches the spatial state:
        // the server sends ChannelList once at login and
        // ChannelUpdated only on a settings change.
        on_channel_changed(
            spatial,
            channels_snapshot,
            channel_id,
            app_handle,
            server,
            is_voice,
        );
    } else if channel_id != 0 && !is_voice.load(Ordering::Relaxed) {
        // The same room confirmed again while voice is elsewhere: the
        // leave the handover asked for was refused, and the user has
        // joined this room anew (the ask was checked above — a mere
        // roster refresh of that room does not get here). It is a
        // confirmation like any other — the front end and the browser
        // backend take voice on it too, and all three have to agree on
        // where the call is.
        claim_voice(app_handle, server, is_voice).await;
        // A game the user walked away from may be waiting for them
        // here (sdk.rs `returned`)
        app_handle
            .state::<AppState>()
            .sdk_event(crate::app_state::SdkEvent::Moved);
    }

    // Auto-request prekey bundles for users we don't have sessions with.
    // This must happen for ALL channels (including Channel 0) because
    // pairwise sessions are needed for DMs and pokes, not just channel chat.
    // (A text channel's list returned above.)
    ask_listed_bundles(
        channel_id,
        false,
        channel_id,
        &users,
        own_user_id,
        signal,
        tcp_tx,
    )
    .await;

    // Media keys never touch the server: one member of a channel
    // generates one; everyone else receives it from an existing member
    // over a pairwise Signal session (distribute_sender_key_to_user →
    // distribute_media_key_to_user).
    //
    // Which member is the same election that picks who re-keys after
    // somebody leaves: the lowest user id in the roster. "Whoever is
    // alone here" would be the obvious rule and was the old one, but
    // two people arriving in the same instant each see the other in
    // their first roster, so neither is alone, neither mints, and the
    // channel has no key at all until somebody leaves and comes back.
    // Ids only ever increase, so the lowest is the longest-present
    // member and a newcomer never mints over a key that already
    // exists; if two do mint at once, `MediaKeyRing::install` settles
    // it the same way on every client. Under the group key nobody
    // mints: the room's keys come from its epoch key (`install_gk`).
    let have_key = media_key
        .lock()
        .map(|g| g.has_channel(channel_id))
        .unwrap_or(false);
    let we_mint = {
        let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        sig.channels.media_key_minter(channel_id) == Some(own_user_id) && !sig.gk.on()
    };
    if channel_id != 0 && !have_key && we_mint {
        match MediaKey::generate(channel_id, 0, own_user_id) {
            Ok(key) => {
                install_media_key(media_key, channel_id, key, app_handle, server);
                info!(channel_id, members = users.len(), "generated media key");
            }
            Err(e) => error!(channel_id, "media key generation failed: {}", e),
        }
    }

    emit_server(
        app_handle,
        server,
        "user-list",
        serde_json::json!({"channel_id": channel_id, "users": users}),
    );
}

/// `ServerMessage::UserJoined`.
pub(super) async fn on_user_joined(cx: &ConnCtx, user: &UserInfo) {
    let app_handle = &cx.app;
    let media_key = &cx.media_key;
    let channel_id_store = &cx.channel_id;
    let signal = &cx.signal;
    let tcp_tx = &cx.tcp_tx;
    let channels_snapshot = &cx.channels;
    let own_user_id = cx.own_user_id;
    let server: &str = &cx.server;
    let live = cx.tcp_tx.proto() >= LIVE_PATH_SINCE;
    // Auto-request prekey bundle for new user (all channels, needed for DMs/pokes)
    let own_room = channel_id_store.load(Ordering::Relaxed);
    ask_listed_bundles(
        user.channel_id,
        is_text_channel(channels_snapshot, user.channel_id),
        own_room,
        std::slice::from_ref(user),
        own_user_id,
        signal,
        tcp_tx,
    )
    .await;

    // Somebody joined a channel we are in. Nobody else will tell them
    // our sender key: a text channel does not move us, so we get no
    // UserList of our own, and waiting for them to key us first only
    // works if they happen to have no session with us yet. So the
    // member does it, here, for voice and text alike.
    let keyed_up = {
        let own_channel = channel_id_store.load(Ordering::Relaxed);
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        // The same question the browser asks, in the same words: is
        // this a channel we are in? (It used to be "do we hold a
        // roster for it", which is the same answer by a different
        // route — one question, one predicate.)
        // Not a text channel on the live path: a key goes there only to who a
        // check named, never because a relay said someone joined.
        if user.user_id != own_user_id
            && sig.channels.in_channel(own_channel, user.channel_id)
            && (!live || user.channel_id == own_channel)
        {
            sig.channels.add_member(user.channel_id, user.user_id);
            sig.established_sessions.contains(&user.user_id)
        } else {
            false
        }
    };
    // Never for channel 0: it is where everybody stands who is in no
    // voice channel, and there is nothing there to encrypt.
    if keyed_up && user.channel_id != 0 {
        distribute_sender_key_to_user(
            user.channel_id,
            user.user_id,
            own_user_id,
            signal,
            media_key,
            tcp_tx,
        )
        .await;
    }

    emit_server(app_handle, server, "user-joined", user);
}

/// `ServerMessage::UserLeft`.
pub(super) async fn on_user_left(cx: &ConnCtx, user_id: UserId, channel_id: ChannelId) {
    let app_handle = &cx.app;
    let media_key = &cx.media_key;
    let channel_id_store = &cx.channel_id;
    let signal = &cx.signal;
    let tcp_tx = &cx.tcp_tx;
    let spatial = &cx.spatial;
    let channels_snapshot = &cx.channels;
    let gk = &cx.gk;
    let own_user_id = cx.own_user_id;
    let server: &str = &cx.server;
    let account = cx.account.as_deref();
    // Leaving a text channel is not leaving the server: the person is
    // still online, still someone we DM, still in our voice channel
    // perhaps. Only that channel's group keys go.
    if is_text_channel(channels_snapshot, channel_id) {
        {
            let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
            sig.channels.drop_member(channel_id, user_id);
            if user_id == own_user_id {
                // Our own chain there goes with the subscription. It
                // used to be left behind, so re-joining wrote on the
                // key every former member still had.
                let SignalState {
                    stores, channels, ..
                } = &mut *sig;
                channels.forget_channel(stores.as_mut(), own_user_id, channel_id);
            } else if sig.channels.is_text(channel_id) {
                // Somebody else walked out of a channel we are in: the
                // chain key they hold must stop working, so our next
                // message there starts a new one (rotate_sender_key_if_stale).
                sig.channels.note_stale(channel_id);
            }
        }
        // Out of the channel's log too: the relay took us out of it
        // (1.0, D10), and a rejoin keeps it again
        if user_id == own_user_id {
            crate::gk_net::untrack(gk, channel_id).await;
            if let Some(link) = account {
                let log = channels_snapshot
                    .lock()
                    .ok()
                    .and_then(|c| {
                        c.iter()
                            .find(|ch| ch.channel_id == channel_id)
                            .map(|ch| ch.log.clone())
                    })
                    .unwrap_or_default();
                if !log.is_empty() {
                    let a = link.session().leave(&log, false);
                    crate::account::run(app_handle, server, tcp_tx, a).await;
                }
            }
        }
        emit_server(
            app_handle,
            server,
            "user-left",
            serde_json::json!({"user_id": user_id, "channel_id": channel_id}),
        );
        return;
    }

    crate::gk_net::user_gone(gk, user_id);
    // Clean up E2E state for departing user
    let left_our_room;
    {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        // The pairwise session stays. It is per person and per
        // connection, not per room: they are still someone we DM, and
        // now they may be in text channels with us that a voice leave
        // says nothing about. Forgetting it made their next appearance
        // anywhere run X3DH a second time — two session states for one
        // person, which is the `MAC verification failed` followed by a
        // decrypt "with PREVIOUS session state" — and made us skip
        // handing them our sender key when they turned up next door.
        // Only the channel they left. Walking out of a voice room says
        // nothing about the text channels we still share with them, and
        // forgetting those keys there would leave both sides unable to
        // read the other with nothing left to trigger a re-key.
        sig.channels.drop_member(channel_id, user_id);
        // They kept the chain key of every channel we shared; our next
        // message in the one we stand in starts a fresh one.
        if user_id != own_user_id && channel_id == channel_id_store.load(Ordering::Relaxed) {
            sig.channels.note_stale(channel_id);
        }
        left_our_room =
            user_id != own_user_id && channel_id == channel_id_store.load(Ordering::Relaxed);
    }
    // Their copy of the room's media key stops working from the next
    // generation on; the sender-key half of the same idea is the
    // `note_stale` above. Channel 0 has no media key to rotate: it is
    // no room, only where people stand who are in none.
    if left_our_room && channel_id != 0 {
        rotate_media_key_if_minter(
            channel_id,
            own_user_id,
            signal,
            media_key,
            tcp_tx,
            app_handle,
            server,
        )
        .await;
    }

    // Forget where they stood — the id is reused for the next joiner,
    // and so are the extra ways a game had us hearing them, and the
    // glide that was carrying them there.
    if let Ok(mut sp) = spatial.lock() {
        sp.sources.remove(&user_id);
        sp.layers.remove(&user_id);
        sp.motion.remove(&user_id);
    }

    emit_server(
        app_handle,
        server,
        "user-left",
        serde_json::json!({"user_id": user_id, "channel_id": channel_id}),
    );
}

/// `ServerMessage::UserMuted`.
pub(super) fn on_user_muted(cx: &ConnCtx, user_id: UserId, muted: bool) {
    let app_handle = &cx.app;
    let server: &str = &cx.server;
    let in_voice = || cx.is_voice.load(Ordering::Relaxed);
    emit_server(
        app_handle,
        server,
        "user-muted",
        serde_json::json!({"user_id": user_id, "muted": muted}),
    );
    if in_voice() {
        app_handle
            .state::<AppState>()
            .sdk_event(SdkEvent::Muted { user_id, muted });
    }
}

/// `ServerMessage::UserDeafened`.
pub(super) fn on_user_deafened(cx: &ConnCtx, user_id: UserId, deafened: bool) {
    let app_handle = &cx.app;
    let server: &str = &cx.server;
    let in_voice = || cx.is_voice.load(Ordering::Relaxed);
    emit_server(
        app_handle,
        server,
        "user-deafened",
        serde_json::json!({"user_id": user_id, "deafened": deafened}),
    );
    if in_voice() {
        app_handle
            .state::<AppState>()
            .sdk_event(SdkEvent::Deafened { user_id, deafened });
    }
}

/// `ServerMessage::ChannelCreated`.
pub(super) fn on_channel_created(cx: &ConnCtx, channel: ChannelInfo) {
    let app_handle = &cx.app;
    let channels_snapshot = &cx.channels;
    let server: &str = &cx.server;
    upsert_channel(channels_snapshot, channel.clone());
    emit_server(app_handle, server, "channel-created", &channel);
}

/// `ServerMessage::ChannelDeleted`.
pub(super) async fn on_channel_deleted(cx: &ConnCtx, channel_id: ChannelId) {
    let app_handle = &cx.app;
    let signal = &cx.signal;
    let channels_snapshot = &cx.channels;
    let gk = &cx.gk;
    let server: &str = &cx.server;
    if let Ok(mut list) = channels_snapshot.lock() {
        list.retain(|c| c.channel_id != channel_id);
    }
    {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        let own = sig.own_user_id.unwrap_or(0);
        let SignalState {
            stores, channels, ..
        } = &mut *sig;
        channels.forget_channel(stores.as_mut(), own, channel_id);
    }
    crate::gk_net::untrack(gk, channel_id).await;
    emit_server(
        app_handle,
        server,
        "channel-deleted",
        serde_json::json!({"channel_id": channel_id}),
    );
}

/// `ServerMessage::ChannelError`.
pub(super) async fn on_channel_error(cx: &ConnCtx, reason: String) {
    let app_handle = &cx.app;
    let channel_id_store = &cx.channel_id;
    let tcp_tx = &cx.tcp_tx;
    let is_voice = &cx.is_voice;
    let server: &str = &cx.server;
    // A leave the relay refused (its join budget: the leave left voice here at
    // once, dive 6 F10) still seats us in the room: asked again once the budget
    // has a token (2 a second), until it is taken (review F10-R1)
    if !is_voice.load(Ordering::Relaxed) && channel_id_store.load(Ordering::Relaxed) != 0 {
        let tx = tcp_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            let _ = send_tcp_message(
                &tx,
                &ClientMessage::JoinChannel {
                    channel_id: 0,
                    password: None,
                },
            )
            .await;
        });
    }
    emit_server(
        app_handle,
        server,
        "channel-error",
        serde_json::json!({"reason": reason.clone()}),
    );
    // A mod waiting for its `hello` join learns why it failed — the
    // one event every connection publishes, because the join it waits
    // for is not on the voice connection yet; it names the server.
    app_handle
        .state::<AppState>()
        .sdk_event(SdkEvent::ChannelError {
            server: server.to_string(),
            reason,
        });
}

/// `ServerMessage::ChannelUpdated`.
pub(super) async fn on_channel_updated(cx: &ConnCtx, channel: ChannelInfo) {
    let app_handle = &cx.app;
    let channel_id_store = &cx.channel_id;
    let spatial = &cx.spatial;
    let channels_snapshot = &cx.channels;
    let is_voice = &cx.is_voice;
    let gk = &cx.gk;
    let server: &str = &cx.server;
    upsert_channel(channels_snapshot, channel.clone());
    apply_channel_proximity(
        spatial,
        channels_snapshot,
        channel_id_store.load(Ordering::Relaxed),
        app_handle,
        server,
        is_voice,
    );
    emit_server(app_handle, server, "channel-updated", &channel);
    crate::gk_net::channels_changed(gk).await;
}

/// Replace the cached channel list.
pub(super) fn set_channels(
    cache: &Arc<std::sync::Mutex<Vec<ChannelInfo>>>,
    channels: Vec<ChannelInfo>,
) {
    if let Ok(mut list) = cache.lock() {
        *list = channels;
    }
}

/// Insert or replace one channel in the cache.
pub(super) fn upsert_channel(
    cache: &Arc<std::sync::Mutex<Vec<ChannelInfo>>>,
    channel: ChannelInfo,
) {
    if let Ok(mut list) = cache.lock() {
        match list.iter_mut().find(|c| c.channel_id == channel.channel_id) {
            Some(existing) => *existing = channel,
            None => list.push(channel),
        }
    }
}

/// Whether a channel id names a text channel, according to the list the
/// server sent. Unknown ids read as "not text", which is the safe way round:
/// the voice path is what every existing channel takes.
pub(super) fn is_text_channel(
    cache: &Arc<std::sync::Mutex<Vec<ChannelInfo>>>,
    channel_id: u32,
) -> bool {
    cache
        .lock()
        .ok()
        .map(|list| list.iter().any(|c| c.channel_id == channel_id && c.text))
        .unwrap_or(false)
}

/// Create a new channel.
#[tauri::command]
pub async fn create_channel(
    state: State<'_, AppState>,
    server: String,
    name: String,
    password: Option<String>,
    proximity: Option<String>,
    anonymous: Option<bool>,
    text: Option<bool>,
) -> Result<(), String> {
    if name.is_empty() || name.len() > 128 {
        return Err("channel name must be 1-128 characters".into());
    }
    if let Some(ref pw) = password {
        if pw.len() > 128 {
            return Err("password too long".into());
        }
    }
    let proximity = parse_proximity(proximity.as_deref())?;
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    let text = text.unwrap_or(false);
    // The server seats the creator in a new voice channel
    if !text {
        network::ask_voice(&connection.voice_asked_at);
    }
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::CreateChannel {
            name,
            password,
            proximity,
            anonymous: anonymous.unwrap_or(false),
            text,
        },
    )
    .await
}

/// Follow these text channels, whole or quiet, in one frame. It tells nobody, and a gate or
/// a channel that is not there comes back in `TextJoined`'s `refused`, in the same words.
#[tauri::command]
pub async fn join_text_channels(
    state: State<'_, AppState>,
    server: String,
    mut channels: Vec<u32>,
    mut quiet: Vec<u32>,
) -> Result<(), String> {
    channels.sort_unstable();
    channels.dedup();
    quiet.sort_unstable();
    quiet.dedup();
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    connection
        .signal
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .channels
        .live_set_quiet(&quiet, true);
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::JoinTextChannels { channels, quiet },
    )
    .await
}

/// Take followed channels whole or quiet: going quiet is no exit, and whole again is
/// answered like a join.
#[tauri::command]
pub async fn set_quiet(
    state: State<'_, AppState>,
    server: String,
    channels: Vec<u32>,
    quiet: bool,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    connection
        .signal
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .channels
        .live_set_quiet(&channels, quiet);
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::SetQuiet { channels, quiet },
    )
    .await
}

/// A page of who is in a channel, from past `after`: `channel-page` answers.
#[tauri::command]
pub async fn request_channel_page(
    state: State<'_, AppState>,
    server: String,
    channel_id: u32,
    after: u32,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::RequestChannelPage { channel_id, after },
    )
    .await
}

/// A page of the lobby from past `after`, sections then A-Z, with names starting `prefix`
/// if it is not empty (protocol 25): `lobby-page` answers.
#[tauri::command]
pub async fn request_lobby_page(
    state: State<'_, AppState>,
    server: String,
    after: Option<voipc_protocol::types::LobbyCursor>,
    prefix: String,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::RequestLobbyPage { after, prefix },
    )
    .await
}

/// Who these are, if online (protocol 25): `users` answers.
#[tauri::command]
pub async fn lookup_users(
    state: State<'_, AppState>,
    server: String,
    ids: Vec<u32>,
    names: Vec<String>,
    accounts: Vec<[u8; 16]>,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::LookupUsers {
            ids,
            names,
            accounts,
        },
    )
    .await
}

/// The lobby's list is on screen, or not: while the lobby is small its joins come by name.
#[tauri::command]
pub async fn watch_lobby(
    state: State<'_, AppState>,
    server: String,
    on: bool,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    network::send_tcp_message(&connection.tcp_tx, &ClientMessage::WatchLobby { on }).await
}

/// Change a channel's other options (creator, or an admin for a channel from
/// channels.json). `None` leaves an option as it is.
#[tauri::command]
pub async fn set_channel_options(
    state: State<'_, AppState>,
    server: String,
    channel_id: u32,
    options: voipc_protocol::types::ChannelOptions,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::SetChannelOptions {
            channel_id,
            options,
        },
    )
    .await
}

/// Parse the UI's proximity string. None keeps the channel non-positional.
pub(crate) fn parse_proximity(mode: Option<&str>) -> Result<ProximityMode, String> {
    match mode {
        None | Some("off") => Ok(ProximityMode::Off),
        Some("2d") => Ok(ProximityMode::TwoD),
        Some("3d") => Ok(ProximityMode::ThreeD),
        Some(other) => Err(format!("unknown proximity mode: {other}")),
    }
}

/// Change a channel's proximity mode (creator, or an admin for a channel from
/// channels.json).
#[tauri::command]
pub async fn set_channel_proximity(
    state: State<'_, AppState>,
    server: String,
    channel_id: u32,
    proximity: String,
) -> Result<(), String> {
    let proximity = parse_proximity(Some(&proximity))?;
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::SetChannelProximity {
            channel_id,
            proximity,
        },
    )
    .await
}

/// Change a channel's password (creator only).
#[tauri::command]
pub async fn set_channel_password(
    state: State<'_, AppState>,
    server: String,
    channel_id: u32,
    password: Option<String>,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::SetChannelPassword {
            channel_id,
            password,
        },
    )
    .await
}

/// Request the user list of a channel without joining it (preview).
#[tauri::command]
pub async fn request_channel_users(
    state: State<'_, AppState>,
    server: String,
    channel_id: u32,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::RequestChannelUsers { channel_id },
    )
    .await
}

/// Display names and pictures of these accounts (`ServerMessage::Profiles`).
#[tauri::command]
pub async fn profiles_get(
    state: State<'_, AppState>,
    server: String,
    accounts: Vec<[u8; 16]>,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    network::send_tcp_message(&connection.tcp_tx, &ClientMessage::ProfilesGet { accounts }).await
}

/// A profile picture's file (`ServerMessage::ProfilePicture`), for the sanitizer.
#[tauri::command]
pub async fn profile_picture_get(
    state: State<'_, AppState>,
    server: String,
    hash: [u8; 32],
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::ProfilePictureGet { hash },
    )
    .await
}

/// Invite a user to your channel, as its creator or on `voipc:channels` (the relay decides).
#[tauri::command]
pub async fn send_invite(
    state: State<'_, AppState>,
    server: String,
    channel_id: u32,
    target_user_id: u32,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::SendInvite {
            channel_id,
            target_user_id,
        },
    )
    .await
}

/// Decline a channel invite.
#[tauri::command]
pub async fn decline_invite(
    state: State<'_, AppState>,
    server: String,
    channel_id: u32,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::DeclineInvite { channel_id },
    )
    .await
}
