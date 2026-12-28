//! A connection's messages from the relay, routed: `handle_server_message` hands the ones the page
//! takes as they are to it (the `passthrough` table) and the rest to their domain's handler in the
//! modules below, which share what stays here (`emit_server`, `init_signal`, `SeenCheck`,
//! `group_key_on`). The connection's other parts are modules below too (`connect` opens it).

// The handlers `handle_server_message` routes to, by domain (the browser has the same parts)
pub(crate) mod camera;
pub(crate) mod camera_view;
pub(crate) mod e2e;
pub(crate) mod messaging;
pub(crate) mod moderation;
pub(crate) mod roster;
pub(crate) mod share;

use std::collections::{HashMap, HashSet, VecDeque};

use std::ops::ControlFlow;
use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering,
};
use std::sync::{Arc, PoisonError};

use bytes::BytesMut;
use tauri::Emitter;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
// Not desktop-only any more: the SDK event publishers reach for AppState
// through the handle, and those run on every platform even though the SDK
// listener itself does not exist on Android.
use tauri::Manager;
use tracing::{debug, error, info, warn};
use wtransport::error::SendDatagramError;
use wtransport::{Connection, SendStream};

use crate::edge_view::{self, EdgeCmd};
use crate::transport::{Conn, DatagramIn, VideoIn};

use voipc_crypto::media_keys::{MediaKey, MediaKeyRing};
use voipc_protocol::codec::{encode_client_msg, try_decode_frame, APP_VERSION, PROTOCOL_VERSION};
use voipc_protocol::compat::{
    decode_server_msg_from, encode_client_msg_for, OLDEST_RELAY_PROTOCOL,
};
use voipc_protocol::messages::{AuthStep, ClientMessage, ServerMessage, REFUSED_VERSION};
use voipc_protocol::types::*;
use voipc_protocol::video::{
    FrameGrouper, ScreenShareAudioPacket, VideoPacket, SCREEN_AUDIO_HEADER_SIZE, VIDEO_HEADER_SIZE,
};
use voipc_protocol::voice::{PositionPayload, VoicePacket, VoicePacketType};
use voipc_share::viewer::{Assembly, Decode, FrameBudget, MAX_DECODE_BATCH};

use crate::app_state::{
    encrypt_pairwise, with_keys, ActiveConnection, AppState, PendingTarget, SdkEvent, ShareHandles,
    SignalState,
};
use crate::screenshare;
use crate::transport::CONNECT_TIMEOUT;

pub(crate) use self::e2e::rotate_sender_key_if_stale;
use self::e2e::{
    ask_listed_bundles, check_seen_now, distribute_sender_key_to_user, install_media_key,
    request_prekey_bundles_for_users, rotate_media_key_if_minter,
};
pub(crate) use self::messaging::ask_history;
use self::messaging::{
    ask_room_history, drain_pending_channel_messages, drain_pending_dms, drain_ready_dms,
    history_sources_of,
};

mod compat;
mod control;
mod lifecycle;
mod live;
use self::compat::{guest_keys, guest_sign_in};
pub(crate) use self::compat::{note_refusal, older_relay, Refusal};
use self::control::{control_reader_task, control_writer_task};
pub(crate) use self::control::{send_tcp_message, send_tcp_message_sync, ConnCtx, ControlTx};
#[cfg(test)]
use self::control::{ControlPacer, Inbound, INBOUND_BURST, INBOUND_PER_SEC};
use self::lifecycle::emit_lost;
#[cfg(not(target_os = "android"))]
pub(crate) use self::lifecycle::quit_undone;
#[cfg(test)]
use self::lifecycle::{all_within, lost_unless, QUIT_GOODBYE};
pub(crate) use self::lifecycle::{quit_all, teardown};
pub(crate) use self::live::run_live;
use self::live::{live_task, run_live_frame};
pub(crate) use self::roster::is_text_channel;

pub(crate) mod capture;
pub(crate) mod key_health;
pub(crate) mod mixer;
mod receive;
mod seat;
mod send;
pub(crate) mod spatial;
#[cfg(test)]
use self::capture::mic_error_text;
pub(crate) use self::capture::{
    end_of_transmission, spawn_capture_encode_task, MicOpener, INPUT_DEVICE_CHANGES, PTT_KEYS,
    WARM_PTT,
};
#[cfg(test)]
use self::capture::{gate_starts_held, key_news, rebuild_due, EOT_REPEAT_GAP};
use self::mixer::{log_due, VoiceMixer, MAX_MIX_SOURCES, SCREEN_AUDIO_FLAG};
#[cfg(test)]
use self::mixer::{mix_layers, LayerMix, PlayedLost, UPLINK_FIGURE_MS};
pub(crate) use self::mixer::{ShareSoundCounts, VoiceQuality};
#[cfg(test)]
use self::receive::Unshown;
use self::receive::{datagram_receiver_task, video_decode_render_task, video_stream_receiver_task};
use self::seat::{
    apply_channel_proximity, claim_voice, clear_voice, leave_voice, on_channel_changed,
    seat_wants_ask, take_voice_ask,
};
pub(crate) use self::seat::{
    ask_voice, leave_voice_now, person_moves, release_holds, stands_in, VoiceAsks,
};
#[cfg(test)]
use self::seat::{voice_ask_fresh, VOICE_ASK_TTL_MS};
#[cfg(test)]
use self::send::{
    congested, fragment_due, key_spread, link_counts_step_down, majority_reached,
    send_position_parts, HandedFrames, PathSample, HANDED_WINDOW, KEY_BURST_FRAMES,
    KEY_SPREAD_BURST, KEY_SPREAD_MAX,
};
use self::send::{
    congestion_task, datagram_sender_task, latency_task, link_summary_steps_down,
    loss_summary_steps_down, position_beacon_task, reports_step_down, tunnel_datagram_task,
    tunnel_video_task, video_stream_sender_task, LOSS_REPORT_TTL_MS,
};
pub(crate) use self::send::{open_media, VideoInFlight};

mod connect;
mod kept;
pub(crate) use self::connect::{connect_to_server, parse_address};

#[cfg(test)]
use self::e2e::asks_bundles;

/// Emit an event that belongs to one server, as `{server, data}` with `data`
/// exactly the payload it always had, so the UI files it under that server.
pub fn emit_server<S: serde::Serialize + Clone>(
    app: &tauri::AppHandle,
    server: &str,
    event: &str,
    data: S,
) {
    #[derive(serde::Serialize, Clone)]
    struct Tagged<'a, S> {
        server: &'a str,
        data: S,
    }
    let _ = app.emit(event, Tagged { server, data });
}

/// Signal stores for `identity` with a fresh signed pre-key and one-time
/// pre-keys, kept in `signal`, and the bundle the server hands to peers.
pub(crate) fn init_signal(
    signal: &Arc<std::sync::Mutex<SignalState>>,
    identity_key_pair: &libsignal_protocol::IdentityKeyPair,
) -> Result<PreKeyBundleData, String> {
    let mut signal = signal.lock().map_err(|e| e.to_string())?;
    info!("initializing Signal Protocol state");
    let registration_id: u32 = rand::random();
    let mut stores = voipc_crypto::SignalStores::new(identity_key_pair, registration_id);
    voipc_crypto::prekey::generate_prekeys(&mut stores, identity_key_pair)
        .map_err(|e| format!("failed to generate prekeys: {e}"))?;
    let bundle = voipc_crypto::prekey::bundle(&stores)
        .map_err(|e| format!("failed to read the pre-key bundle: {e}"))?;
    signal.stores = Some(stores);
    signal.initialized = true;
    info!("Signal Protocol state initialized");
    Ok(bundle)
}

/// Dispatch a server message to the appropriate Tauri event.
/// Also handles E2E encryption orchestration (session establishment, sender key
/// distribution, and automatic decryption of encrypted messages).
#[allow(clippy::too_many_arguments)]
async fn handle_server_message(msg: ServerMessage, cx: &ConnCtx) {
    // The context under the names this body has always used
    let ConnCtx {
        app: app_handle,
        channel_id: channel_id_store,
        signal,
        tcp_tx,
        channels: channels_snapshot,
        gk,
        ..
    } = cx;
    let server: &str = &cx.server;
    let account = cx.account.as_deref();
    let live = tcp_tx.proto() >= LIVE_PATH_SINCE;
    // Who is which account, for the pins and for keeping copies of direct
    // messages. The server never sends an account behind a pseudonym, so an
    // anonymous channel adds nothing here.
    let seen: &[UserInfo] = match &msg {
        ServerMessage::UserList { users, .. } | ServerMessage::ChannelUsers { users, .. } => users,
        // Since 25 the lobby comes in pages and lookups, not whole
        ServerMessage::LobbyPage { rows, .. } | ServerMessage::Users { rows, .. } => rows,
        ServerMessage::UserJoined { user } | ServerMessage::UserUpdated { user } => {
            std::slice::from_ref(user)
        }
        _ => &[],
    };
    if let Some(link) = account {
        let a = link.session().note_roster(seen);
        crate::account::run(app_handle, server, tcp_tx, a).await;
    }
    crate::gk_net::note_roster(gk, seen);
    // A bare id in `KeysOwed` goes by these, and a first sight is checked against the pins
    if live && !seen.is_empty() {
        let first = with_keys(signal, |stores, keying| keying.live_note_rows(stores, seen));
        if let Some(link) = account {
            for row in first.unwrap_or_default() {
                if let Some(key) = row.identity {
                    let a = link.session().check_identity(row.user_id, &key);
                    crate::account::run(app_handle, server, tcp_tx, a).await;
                }
            }
        }
    }
    if let ServerMessage::WatchRefused { sharer_user_id, .. } = &msg {
        share::ask_over(&cx.screen, *sharer_user_id);
    }
    // Taken as they are: the event and what of the message it carries (`passthrough`)
    let msg = match passthrough(msg) {
        ControlFlow::Break((event, data)) => {
            emit_server(app_handle, server, event, data);
            return;
        }
        ControlFlow::Continue(msg) => msg,
    };
    match msg {
        // Taken by `passthrough` above, which emits them as they are
        ServerMessage::ChannelLayout { .. }
        | ServerMessage::Profiles { .. }
        | ServerMessage::ProfilePicture { .. }
        | ServerMessage::ServerProfile { .. }
        | ServerMessage::MentionPower { .. }
        | ServerMessage::ChatMods { .. }
        | ServerMessage::PostsHidden { .. }
        | ServerMessage::MyBadges { .. }
        | ServerMessage::GroupStyles { .. }
        | ServerMessage::UserHistorySharing { .. }
        | ServerMessage::UserUpdated { .. }
        | ServerMessage::ListenOnly { .. }
        | ServerMessage::Kicked { .. }
        | ServerMessage::ChannelUsers { .. }
        | ServerMessage::ChannelCounts { .. }
        | ServerMessage::LobbyPage { .. }
        | ServerMessage::WatchRefused { .. }
        | ServerMessage::AdminLoad { .. }
        | ServerMessage::Users { .. }
        | ServerMessage::InviteReceived { .. }
        | ServerMessage::InviteAccepted { .. }
        | ServerMessage::InviteDeclined { .. }
        | ServerMessage::ScreenShareStarted { .. }
        | ServerMessage::ScreenShareStopped { .. }
        | ServerMessage::ScreenShareError { .. }
        | ServerMessage::IdentityKeyChanged { .. }
        | ServerMessage::AdminError { .. }
        | ServerMessage::AdminBans { .. }
        | ServerMessage::AdminBansPaged { .. }
        | ServerMessage::ChannelHistoryRequested { .. } => {}
        ServerMessage::VideoLossReported {
            viewer_user_id,
            frames_dropped,
            frames_received,
        } => share::on_video_loss_reported(cx, viewer_user_id, frames_dropped, frames_received),
        ServerMessage::Restrictions { list } => roster::on_restrictions(cx, list),
        ServerMessage::ReportTakers { takers } => moderation::on_report_takers(cx, takers),
        ServerMessage::ChannelList { channels } => roster::on_channel_list(cx, channels).await,
        // A list too long for one frame. The front end hears it at its end, whole, so a reader
        // of `channel-list` needs to know of no frames.
        ServerMessage::ChannelListMore { channels, more } => {
            roster::on_channel_list_more(cx, channels, more).await
        }
        ServerMessage::UserList { channel_id, users } => {
            roster::on_user_list(cx, channel_id, users).await
        }
        ServerMessage::UserJoined { ref user } => roster::on_user_joined(cx, user).await,
        ServerMessage::UserLeft {
            user_id,
            channel_id,
        } => roster::on_user_left(cx, user_id, channel_id).await,
        ServerMessage::UserMuted { user_id, muted } => roster::on_user_muted(cx, user_id, muted),
        ServerMessage::UserDeafened { user_id, deafened } => {
            roster::on_user_deafened(cx, user_id, deafened)
        }
        ServerMessage::Ping { timestamp } => {
            // Reply to server keepalive ping to prevent idle disconnect
            let _ = send_tcp_message(tcp_tx, &ClientMessage::Ping { timestamp }).await;
        }
        ServerMessage::Pong { timestamp: _ } => {
            // Displayed latency comes from QUIC's RTT estimate (latency_task)
            // instead: this Pong also answers our echo of the server's
            // keepalive ping, where the timestamp is the SERVER's clock —
            // computing a "RTT" from it yielded clock skew, not latency.
        }
        ServerMessage::ServerShutdown { reason } => lifecycle::on_server_shutdown(cx, reason).await,
        ServerMessage::MovedToChannel { channel_id } => {
            info!("moved to channel {}", channel_id);
        }
        ServerMessage::ChannelCreated { channel } => roster::on_channel_created(cx, channel),
        ServerMessage::ChannelDeleted { channel_id } => {
            roster::on_channel_deleted(cx, channel_id).await
        }
        ServerMessage::ChannelError { reason } => roster::on_channel_error(cx, reason).await,
        ServerMessage::ChannelUpdated { channel } => roster::on_channel_updated(cx, channel).await,
        ServerMessage::PokeReceived {
            from_user_id,
            from_username,
            ciphertext,
            message_type,
            account: from_account,
        } => {
            messaging::on_poke_received(
                cx,
                from_user_id,
                from_username,
                ciphertext,
                message_type,
                from_account,
            )
            .await
        }
        ServerMessage::WatchingScreenShare {
            sharer_user_id,
            codec,
            same_clock,
        } => share::on_watching_screen_share(cx, sharer_user_id, codec, same_clock).await,
        ServerMessage::StoppedWatchingScreenShare { reason } => {
            share::on_stopped_watching_screen_share(cx, reason).await
        }
        ServerMessage::ViewerCountChanged { viewer_count } => {
            share::on_viewer_count_changed(cx, viewer_count)
        }
        ServerMessage::KeyframeRequested => share::on_keyframe_requested(cx).await,
        // ── E2E Encryption: PreKeyBundle → establish session + distribute sender keys ──
        ServerMessage::PreKeyBundle { user_id, bundle } => {
            e2e::on_pre_key_bundle(cx, user_id, bundle).await
        }
        ServerMessage::PreKeyBundleUnavailable { user_id } => {
            e2e::on_pre_key_bundle_unavailable(cx, user_id)
        }
        // During a key job they wait for its end: a refill per 50 hellos is a fifth on top
        // of the job's own upload
        ServerMessage::PreKeysLow { .. } if live => {
            run_live_frame(
                &msg,
                app_handle,
                server,
                tcp_tx,
                signal,
                account,
                channel_id_store,
                channels_snapshot,
            )
            .await;
        }
        ServerMessage::PreKeysLow { .. } => e2e::on_pre_keys_low(cx),
        ServerMessage::DirectMessageUndelivered { target_user_id } => {
            messaging::on_direct_message_undelivered(cx, target_user_id)
        }
        // ── E2E: Encrypted direct message → decrypt and emit as plaintext ──
        ServerMessage::EncryptedDirectChatMessage {
            from_user_id,
            from_username,
            to_user_id,
            ciphertext,
            message_type,
            timestamp,
            account: from_account,
        } => messaging::on_encrypted_direct_chat_message(
            cx,
            from_user_id,
            from_username,
            to_user_id,
            ciphertext,
            message_type,
            timestamp,
            from_account,
        ),
        // ── E2E: Encrypted channel message → decrypt and emit as plaintext ──
        ServerMessage::EncryptedChannelChatMessage {
            channel_id,
            user_id,
            username,
            ciphertext,
            timestamp,
        } => messaging::on_encrypted_channel_chat_message(
            cx, channel_id, user_id, username, ciphertext, timestamp,
        ),
        // Under the group key no key comes this way (`group_key_on`): taking one
        // would reciprocate, flush queued chat on the old path and install a
        // media key over the room's epoch keys, all of which the relay drops
        ServerMessage::SenderKeyReceived { .. } | ServerMessage::MediaKeyReceived { .. }
            if group_key_on(signal) =>
        {
            debug!("a key on the old path under the group key, ignored");
        }
        // ── E2E: Sender key received → decrypt pairwise, process, reciprocate ──
        ServerMessage::SenderKeyReceived {
            channel_id,
            from_user_id,
            distribution_message,
            message_type,
        } => {
            e2e::on_sender_key_received(
                cx,
                channel_id,
                from_user_id,
                distribution_message,
                message_type,
            )
            .await
        }
        ServerMessage::MediaKeyReceived {
            channel_id,
            from_user_id,
            encrypted_media_key,
            message_type,
        } => {
            e2e::on_media_key_received(
                cx,
                channel_id,
                from_user_id,
                encrypted_media_key,
                message_type,
            )
            .await
        }
        // ── Moderation ──
        ServerMessage::AdminStatus { user_id, is_admin } => {
            moderation::on_admin_status(cx, user_id, is_admin)
        }
        // The live path's frames (protocol 21): `ChannelKeying` says what each comes to
        ServerMessage::TextJoined { .. }
        | ServerMessage::KeysOwed { .. }
        | ServerMessage::SessionAsked { .. }
        | ServerMessage::SessionHello { .. }
        | ServerMessage::TextKeyReceived { .. }
        | ServerMessage::KeyWanted { .. }
        | ServerMessage::ChannelPage { .. }
        | ServerMessage::ChannelMarks { .. }
        | ServerMessage::Evicted { .. }
        | ServerMessage::ChannelExits { .. }
        | ServerMessage::TextPost { .. }
        | ServerMessage::MemberGone { .. } => {
            run_live_frame(
                &msg,
                app_handle,
                server,
                tcp_tx,
                signal,
                account,
                channel_id_store,
                channels_snapshot,
            )
            .await;
            match &msg {
                ServerMessage::TextJoined { joined, refused } => {
                    crate::gk_net::text_joined(gk, joined, refused).await
                }
                ServerMessage::Evicted { channel_id, .. } => {
                    crate::gk_net::untrack(gk, *channel_id).await
                }
                _ => {}
            }
        }
        ServerMessage::Disconnected { reason } => lifecycle::on_disconnected(cx, reason),
        ServerMessage::ChannelHistoryReceived {
            channel_id,
            from_user_id,
            from_username,
            ciphertext,
            message_type,
        } => messaging::on_channel_history_received(
            cx,
            channel_id,
            from_user_id,
            from_username,
            ciphertext,
            message_type,
        ),
        ServerMessage::Account(reply) => live::on_account(cx, reply).await,
        ServerMessage::Authenticated { .. }
        | ServerMessage::AuthError { .. }
        | ServerMessage::AuthStep(_)
        | ServerMessage::Refused { .. } => {}
        // files.rs takes them before they get here
        ServerMessage::FileUploadReady { .. }
        | ServerMessage::FileStored { .. }
        | ServerMessage::FileReady { .. }
        | ServerMessage::FileRefused { .. }
        | ServerMessage::FileWanted { .. }
        | ServerMessage::FileSeeking { .. }
        | ServerMessage::FileUnavailable { .. }
        | ServerMessage::EmoteList { .. }
        | ServerMessage::EmoteTicket { .. }
        | ServerMessage::EmoteError { .. } => {}
        // The group key (protocol 26): `gk_net` takes it
        ServerMessage::GroupKeys { on, run, clock } => {
            crate::gk_net::group_keys(gk, on, run, clock).await;
        }
        ServerMessage::EpochIn { .. }
        | ServerMessage::EpochWait { .. }
        | ServerMessage::EpochDue { .. }
        | ServerMessage::EpochStale { .. }
        | ServerMessage::EpochLists { .. }
        | ServerMessage::KeyringIn { .. }
        | ServerMessage::EpochExit { .. }
        | ServerMessage::EpochPostIn { .. }
        | ServerMessage::EpochBlob { .. }
        | ServerMessage::EpochNamesIn { .. }
        | ServerMessage::EpochRefused { .. }
        | ServerMessage::VoiceSeats { .. }
        | ServerMessage::EpochReseated { .. }
        | ServerMessage::EpochPostTaken { .. } => crate::gk_net::frame(gk, &msg).await,
        ServerMessage::WatchAt {
            sharer_user_id,
            placement,
            edge,
        } => share::on_watch_at(cx, sharer_user_id, placement, edge).await,
        ServerMessage::VideoLossSummary { reporters, viewers } => {
            share::on_video_loss_summary(cx, reporters, viewers)
        }
        ServerMessage::ShareLinkSummary {
            viewers,
            dropped,
            behind,
        } => share::on_share_link_summary(cx, viewers, dropped, behind),
        // The cameras we watch (camera_view.rs)
        ServerMessage::CameraStarted {
            user_id,
            codec,
            width,
            height,
            ..
        } => camera_view::on_camera_started(cx, user_id, codec, width, height),
        ServerMessage::CameraStopped { user_id } => camera_view::on_camera_stopped(cx, user_id),
        // What the relay says of our own camera (camera.rs)
        ServerMessage::CameraViewerCount { count, .. } => camera::on_camera_viewer_count(cx, count),
        ServerMessage::CameraKeyframeRequested => camera::on_camera_keyframe_requested(cx),
        ServerMessage::CameraLinkSummary {
            viewers,
            reporters,
            dropped,
            behind,
        } => camera::on_camera_link_summary(cx, viewers, reporters, dropped, behind),
        ServerMessage::CameraRefused { reason } => camera::on_camera_refused(cx, reason),
        // Protocol 28's codec set: this app picks no codec by its viewers yet
        ServerMessage::ShareViewerCodecs { .. } => {}
        ServerMessage::VoiceLossSummary {
            uplink_permille,
            listeners,
            lossy_listeners,
            worst_downlink_permille,
        } => mixer::on_voice_loss_summary(
            cx,
            uplink_permille,
            listeners,
            lossy_listeners,
            worst_downlink_permille,
        ),
    }
}

/// The server messages the UI takes as they are: each one's event, and what of the message it
/// carries (the browser's passthrough.ts). Any other message comes back as `Continue`, for the
/// handlers. Runs after the roster notes every message gets.
fn passthrough(
    msg: ServerMessage,
) -> ControlFlow<(&'static str, serde_json::Value), ServerMessage> {
    ControlFlow::Break(match msg {
        ServerMessage::ChannelLayout {
            categories,
            channels,
        } => (
            "channel-layout",
            serde_json::json!({ "categories": categories, "channels": channels }),
        ),
        ServerMessage::Profiles { profiles } => ("profiles", serde_json::json!(&profiles)),
        ServerMessage::ProfilePicture { hash, image } => (
            "profile-picture",
            serde_json::json!({ "hash": hash, "image": image }),
        ),
        ServerMessage::ServerProfile {
            name,
            description,
            icon,
        } => (
            "server-profile",
            serde_json::json!({ "name": name, "description": description, "icon": icon }),
        ),
        ServerMessage::MentionPower { user_ids, on } => (
            "mention-power",
            serde_json::json!({ "user_ids": user_ids, "on": on }),
        ),
        ServerMessage::ChatMods { mods } => ("chat-mods", serde_json::json!({ "mods": mods })),
        ServerMessage::PostsHidden { marks } => {
            ("posts-hidden", serde_json::json!({ "marks": marks }))
        }
        ServerMessage::MyBadges { badges } => ("my-badges", serde_json::json!(&badges)),
        ServerMessage::GroupStyles { groups } => ("group-styles", serde_json::json!(&groups)),
        ServerMessage::UserHistorySharing { user_id, enabled } => (
            "user-history-sharing",
            serde_json::json!({"user_id": user_id, "enabled": enabled}),
        ),
        ServerMessage::UserUpdated { user } => ("user-updated", serde_json::json!(user)),
        ServerMessage::ListenOnly { channel_id, on } => (
            "listen-only",
            serde_json::json!({"channel_id": channel_id, "on": on}),
        ),
        ServerMessage::Kicked { channel_id, reason } => (
            "kicked",
            serde_json::json!({"channel_id": channel_id, "reason": reason}),
        ),
        ServerMessage::ChannelUsers { channel_id, users } => (
            "channel-users",
            serde_json::json!({"channel_id": channel_id, "users": users}),
        ),
        ServerMessage::ChannelCounts { counts } => {
            ("channel-counts", serde_json::json!({"counts": counts}))
        }
        ServerMessage::LobbyPage {
            rows,
            next,
            total,
            sections,
            prefix,
        } => (
            "lobby-page",
            serde_json::json!({"rows": rows, "next": next, "total": total, "sections": sections, "prefix": prefix}),
        ),
        ServerMessage::WatchRefused {
            sharer_user_id,
            reason,
        } => (
            "watch-refused",
            serde_json::json!({"sharer_user_id": sharer_user_id, "reason": reason}),
        ),
        ServerMessage::AdminLoad { report } => ("admin-load", serde_json::json!(report)),
        ServerMessage::Users { rows, gone } => {
            ("users", serde_json::json!({"rows": rows, "gone": gone}))
        }
        ServerMessage::InviteReceived {
            channel_id,
            channel_name,
            invited_by,
        } => (
            "invite-received",
            serde_json::json!({"channel_id": channel_id, "channel_name": channel_name, "invited_by": invited_by}),
        ),
        ServerMessage::InviteAccepted {
            channel_id,
            user_id,
        } => (
            "invite-accepted",
            serde_json::json!({"channel_id": channel_id, "user_id": user_id}),
        ),
        ServerMessage::InviteDeclined {
            channel_id,
            user_id,
        } => (
            "invite-declined",
            serde_json::json!({"channel_id": channel_id, "user_id": user_id}),
        ),
        // ── Screenshare events ──
        ServerMessage::ScreenShareStarted {
            user_id,
            username,
            resolution,
        } => (
            "screenshare-started",
            serde_json::json!({"user_id": user_id, "username": username, "resolution": resolution}),
        ),
        ServerMessage::ScreenShareStopped { user_id } => (
            "screenshare-stopped",
            serde_json::json!({"user_id": user_id}),
        ),
        ServerMessage::ScreenShareError { reason } => {
            ("screenshare-error", serde_json::json!({"reason": reason}))
        }
        ServerMessage::IdentityKeyChanged {
            user_id,
            new_identity_key,
        } => (
            "identity-key-changed",
            serde_json::json!({"user_id": user_id, "new_identity_key": new_identity_key}),
        ),
        ServerMessage::AdminError { reason } => {
            ("admin-error", serde_json::json!({"reason": reason}))
        }
        ServerMessage::AdminBans { bans } => ("admin-bans", serde_json::json!({"bans": bans})),
        ServerMessage::AdminBansPaged {
            search,
            offset,
            total,
            bans,
        } => (
            "admin-bans-page",
            serde_json::json!({"search": search, "offset": offset, "total": total, "bans": bans}),
        ),
        // ── Channel history hand-off ──
        ServerMessage::ChannelHistoryRequested {
            channel_id,
            from_user_id,
        } => (
            "channel-history-requested",
            serde_json::json!({"channel_id": channel_id, "from_user_id": from_user_id}),
        ),
        other => return ControlFlow::Continue(other),
    })
}

/// What `account::check_seen` needs, for a handler that shows what it decrypts.
type SeenCheck<'a> = (Option<&'a crate::account::AccountLink>, &'a ControlTx);

// ── E2E Helper functions ─────────────────────────────────────────────────

/// Whether this connection's rooms take their media keys from the group key (`GroupKeys
/// {on: true}`, plan part 5). Then none of the old key path runs here: no media key is
/// minted, rotated, handed over or taken, no sender key goes to a room's members or is taken
/// from one, and the relay drops those in its voice rooms anyway. With no `GroupKeys`, or
/// `on: false`, the old path runs as it always did.
fn group_key_on(signal: &std::sync::Mutex<SignalState>) -> bool {
    signal
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .gk
        .on()
}

use l4f_audio::voice_send::SendMode;

#[cfg(test)]
pub(crate) mod tests;
