// The handlers `handle_server_message` routes to, by domain (the browser has the same parts)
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
    FrameAssembler, FrameGrouper, ScreenShareAudioPacket, VideoPacket, SCREEN_AUDIO_HEADER_SIZE,
    VIDEO_HEADER_SIZE,
};
use voipc_protocol::voice::{PositionPayload, VoicePacket, VoicePacketType};

use crate::app_state::{
    encrypt_pairwise, with_keys, ActiveConnection, AppState, LossTally, PendingTarget, SdkEvent,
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
use self::compat::guest_sign_in;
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

pub(crate) mod capture;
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
pub(crate) use self::mixer::VoiceQuality;
use self::mixer::{log_due, VoiceMixer, MAX_MIX_SOURCES, SCREEN_AUDIO_FLAG};
#[cfg(test)]
use self::mixer::{mix_layers, LayerMix, PlayedLost, UPLINK_FIGURE_MS};
#[cfg(test)]
use self::receive::{chain_intact, FrameBudget, MAX_VIEW_FPS};
use self::receive::{datagram_receiver_task, video_decode_render_task, video_stream_receiver_task};
use self::seat::{
    apply_channel_proximity, claim_voice, clear_voice, leave_voice, on_channel_changed,
    seat_wants_ask, take_voice_ask,
};
pub(crate) use self::seat::{ask_voice, leave_voice_now, release_holds, VoiceAsks};
#[cfg(test)]
use self::seat::{voice_ask_fresh, VOICE_ASK_TTL_MS};
pub(crate) use self::send::open_media;
#[cfg(test)]
use self::send::{congested, send_position_parts, PathSample};
use self::send::{
    congestion_task, datagram_sender_task, latency_task, loss_summary_steps_down, majority_reached,
    position_beacon_task, tunnel_datagram_task, tunnel_video_task, video_stream_sender_task,
    LOSS_REPORT_TTL_MS,
};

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

/// Connect to the server, authenticate, spawn background tasks, and store the connection.
/// Returns the assigned user_id on success.
pub async fn connect_to_server(
    state: &AppState,
    app_handle: tauri::AppHandle,
    address: String,
    username: String,
    accept_invalid_certs: bool,
    account: Option<crate::account::AccountArgs>,
) -> Result<u32, String> {
    // Serialize connects to this server: the reconnect loop and a manual
    // connect can race, and the map lock is not held through the network
    // phase — the loser's tasks would otherwise be overwritten without
    // teardown and leak. Other servers connect in parallel.
    let connect_lock = state
        .connect_locks
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(address.clone())
        .or_default()
        .clone();
    let _connect_guard = connect_lock.lock().await;

    // Replace only this server's connection (e.g. after webview reload). Out of
    // the map under the lock, torn down outside it.
    let old = state.connections.write().await.remove(&address);
    if let Some(old) = old {
        teardown(state, &app_handle, &address, old).await;
        info!(server = %address, "cleaned up stale connection before reconnecting");
    }

    // Signal stores are this connection's own, always: the server reassigns
    // user ids on restart, and libsignal pins identities to "user_N", so a kept
    // store would reject the new holder of an old id. What an account keeps
    // across connections is only its identity key, from its vault.
    let signal = Arc::new(std::sync::Mutex::new(SignalState::default()));

    let (host, port) = parse_address(&address)?;

    // A relay of an older protocol refuses the first try and names its own;
    // the second try speaks that one (`voipc_protocol::compat`, 1.6). The
    // account's secrets serve both tries, and are wiped however this ends.
    struct Wipe(Option<crate::account::AccountArgs>);
    impl Drop for Wipe {
        fn drop(&mut self) {
            if let Some(args) = self.0.take() {
                args.wipe();
            }
        }
    }
    let secrets = Wipe(account);
    let mut proto = PROTOCOL_VERSION;
    let mut relay_version = None;
    let (mut conn, control_send, control_recv, buf, session) = loop {
        // QUIC and its control stream, or the TCP fallback when UDP does not
        // get through (every phase bounded, see transport.rs)
        let (
            crate::transport::Link {
                conn,
                mut control_send,
                mut control_recv,
                binding,
            },
            first_pin,
        ) = crate::transport::connect(&host, port, accept_invalid_certs).await?;
        // A self-signed server met for the first time: what was pinned, for the
        // person to compare with the operator's `voipc-server cert fingerprint`
        if let Some(fingerprint) = first_pin {
            emit_server(
                &app_handle,
                &address,
                "tofu-pinned",
                serde_json::json!({ "fingerprint": fingerprint }),
            );
        }

        // Whatever arrives after the sign-in in the same read goes on to the
        // reader with the rest.
        let mut buf = BytesMut::with_capacity(4096);
        // Guests get a fresh identity per connection (ephemeral by design); an
        // account's comes out of its vault during the sign-in, and its stores
        // are made then (`account::sign_in` calls `init_signal` itself).
        let attempt = match secrets.0.clone() {
            Some(args) => crate::account::sign_in(
                state,
                &app_handle,
                &address,
                &username,
                args,
                &signal,
                &mut control_send,
                &mut control_recv,
                &mut buf,
                proto,
                binding,
            )
            .await
            .map(|(user_id, session_id, link, files, emotes)| {
                (user_id, session_id, Some(link), files, emotes, false)
            }),
            None => guest_sign_in(
                &app_handle,
                &address,
                &username,
                &signal,
                &mut control_send,
                &mut control_recv,
                &mut buf,
                proto,
            )
            .await
            .map(|(user_id, session_id, files, emotes, may_share)| {
                (user_id, session_id, None, files, emotes, may_share)
            }),
        };
        match attempt {
            Ok(session) => break (conn, control_send, control_recv, buf, session),
            Err(Refusal::Older { protocol, version }) => {
                info!(server = %address, protocol, %version, "an older relay: connecting again at its protocol");
                proto = protocol;
                relay_version = Some(version);
            }
            Err(Refusal::Failed(e)) => return Err(e),
        }
    };
    let (user_id, session_id, account, file_limits, emote_access, guest_may_share) = session;

    info!(user_id, session_id, "authenticated with server");
    // Whether this relay keeps files, and how large: the composer's to know
    emit_server(&app_handle, &address, "file-limits", file_limits.clone());
    // Whether this relay has emotes, and how large one may be (never the token)
    emit_server(
        &app_handle,
        &address,
        "emote-limits",
        emote_access.as_ref().map(|a| {
            serde_json::json!({
                "max_emote_bytes": a.max_emote_bytes, "max_sticker_bytes": a.max_sticker_bytes,
                "max_total_bytes": a.max_total_bytes, "max_items": a.max_items,
            })
        }),
    );
    // The relay's protocol, and its version when it is older than ours: the
    // banner, and what the app holds back there (relay-rules.ts)
    emit_server(
        &app_handle,
        &address,
        "relay-version",
        serde_json::json!({ "protocol": proto, "version": relay_version }),
    );

    // The Signal state is this connection's own from birth, so all it needs
    // now is to know who we are here.
    {
        let mut sig = signal.lock().map_err(|e| e.to_string())?;
        sig.own_user_id = Some(user_id);
        // libsignal binds both parties' ids into every pairwise message
        if let Some(stores) = sig.stores.as_mut() {
            stores.own_user_id = user_id;
        }
        if proto >= LIVE_PATH_SINCE {
            sig.channels.live_start(voipc_crypto::time::now_millis());
            sig.channels
                .live_set_metered(state.metered.load(Ordering::Relaxed));
            // What the last connection of this account here kept. A guest keeps nothing.
            if let Some(link) = &account {
                let key = (address.clone(), link.session().account_id());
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
        }
    }

    // No playback stream yet: the mixer opens one when this connection takes
    // voice, and nothing here is audible before that.
    let output_device = state.config().output_device.clone();
    let playback_restart = Arc::new(AtomicBool::new(false));
    let output_device_live = Arc::new(std::sync::Mutex::new(output_device));
    let server: Arc<str> = Arc::from(address.as_str());
    let is_voice = Arc::new(AtomicBool::new(false));
    let voice_asked_at = Arc::new(VoiceAsks::default());

    // Control writer channel.
    //
    // Unbounded, which is the one queue here that has to be. It holds a whole
    // connect — on a full server that is a pre-key bundle request per person
    // and then a key per person per channel, which is thousands of messages on
    // a large one — and the writer lets them out at the rate the server accepts
    // (`ControlPacer`) rather than all at once. The queue is what decouples the
    // two, and a bounded one does not decouple them at all: the task that
    // produces most of those sends is the control *reader*, so a full queue
    // parks it mid-send and it stops reading the socket, for as long as the
    // pacer takes to drain — while the server, its own queue full, silently
    // drops the keys arriving for us. What bounds it is the other end: every
    // message in here answers something the server sent.
    let (tcp_tx, tcp_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let tcp_tx = ControlTx::new(tcp_tx, proto);
    // Voice datagram channel
    let (voice_tx, voice_rx) = mpsc::channel::<Vec<u8>>(256);
    // Video channel (separate from voice to avoid blocking).
    // 512 slots ≈ ~34 frames at 15 fragments/frame — ~1s of headroom before the
    // non-blocking try_send in FrameProcessor reports backpressure, and still
    // room for a full 255-fragment keyframe. Deeper only delays that signal.
    let (video_tx, video_rx) = mpsc::channel::<Vec<u8>>(512);
    // Screen share audio datagram channel
    let (screen_audio_tx, screen_audio_rx) = mpsc::channel::<Vec<u8>>(128);

    // Shared state for media encryption, screen audio, and transmit control
    let screen_audio_send_count = Arc::new(AtomicU32::new(0));
    let screen_audio_recv_count = Arc::new(AtomicU32::new(0));
    let transmitting = Arc::new(AtomicBool::new(false));
    let screen_audio_enabled = Arc::new(AtomicBool::new(true));
    let current_media_key = Arc::new(std::sync::Mutex::new(MediaKeyRing::default()));
    let current_channel_id = Arc::new(AtomicU32::new(0));

    // Screen share video stats
    let screen_video_frames_sent = Arc::new(AtomicU32::new(0));
    let screen_video_bytes_sent = Arc::new(AtomicU64::new(0));
    let screen_video_frames_received = Arc::new(AtomicU32::new(0));
    let screen_video_frames_dropped = Arc::new(AtomicU32::new(0));
    let screen_video_bytes_received = Arc::new(AtomicU64::new(0));
    let screen_video_resolution = Arc::new(AtomicU32::new(0));

    // Video decode channel — assembled video frames sent to a blocking decode task
    // to avoid stalling the UDP receiver (which also handles voice).
    // Tuple: (frame_data, is_keyframe, gap_before), in order, so the decode task
    // sees each loss exactly where it happened.
    let (video_decode_tx, video_decode_rx) = mpsc::channel::<(Vec<u8>, bool, bool)>(64);

    // Render suppression flag — set by the decode task while its reference chain
    // is broken; the stream receiver re-requests a keyframe while it is set.
    let needs_keyframe = Arc::new(AtomicBool::new(false));

    // Last frame-loss signal for our own share (viewer reports, our own path
    // stats); read by the encode thread to step quality down. The tally decides
    // which viewer reports count as loss.
    let share_loss_ms = Arc::new(AtomicU64::new(0));
    let share_loss_tally = Arc::new(std::sync::Mutex::new(LossTally::default()));
    // People watching our share, as the server last counted them. The tally's
    // majority reads it, and the capture task sends nothing while it is 0 —
    // capture may run for the sharer's own preview alone.
    let share_viewers = Arc::new(AtomicU32::new(0));

    // Shared screen share state — created early so the control reader can reset on channel change
    let screen_share_active = Arc::new(AtomicBool::new(false));
    let watching_user_id_shared = Arc::new(AtomicU32::new(0));
    // Codec of the share we are watching (VideoCodec as u8), set from
    // WatchingScreenShare before its first frame arrives.
    let watching_codec = Arc::new(AtomicU8::new(voipc_protocol::types::VideoCodec::H264 as u8));

    // Per-user volume control — shared between voice mixer and commands
    let user_volumes: Arc<std::sync::Mutex<HashMap<u32, f32>>> =
        Arc::new(std::sync::Mutex::new(HashMap::new()));
    // Per-user effect the listener chose, same sharing, same lifetime
    let user_fx: Arc<std::sync::Mutex<HashMap<u32, crate::app_state::LaneFx>>> =
        Arc::new(std::sync::Mutex::new(HashMap::new()));
    let source_levels: Arc<std::sync::Mutex<HashMap<u32, f32>>> =
        Arc::new(std::sync::Mutex::new(HashMap::new()));

    // Proximity chat: positions and the current channel's mode. Seeded from
    // the persisted client settings; the channel's mode arrives with the
    // channel list.
    let spatial = {
        let config = state.config();
        Arc::new(std::sync::Mutex::new(crate::app_state::SpatialState {
            enabled: config.spatial_audio,
            screen_audio_spatial: config.screen_audio_spatial,
            ..Default::default()
        }))
    };
    let channels_snapshot: Arc<std::sync::Mutex<Vec<voipc_protocol::types::ChannelInfo>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));

    // Voice quality stats (read by the get_voice_stats command). The mixer counts into
    // `voice_quality`, and the connection holds the same one: what the connection bars and
    // the stats panel show, and our voice's burst protection (the reader takes the relay's
    // VoiceLossSummary into it)
    let voice_frames_played = Arc::new(AtomicU32::new(0));
    let voice_frames_lost = Arc::new(AtomicU32::new(0));
    let voice_quality = Arc::new(VoiceQuality::default());

    // Voice mixer (1.15: its own thread, l4f_audio::mix_thread) — whenever
    // the playback ring has room, pops one 20ms frame per talker, mixes, and
    // feeds it. Owns the playback stream, which it holds only while this
    // connection has voice (rebuilds it on error); the device is opened on
    // the mixer's own device thread. The receive task hands it packets
    // through a queue (never a lock the mixer holds across a decode), and
    // hears back which ends of transmission a lane took. Started before any
    // task, so a failure leaves nothing behind.
    let (mix_in, mix_inbox) = l4f_audio::mix_thread::handover();
    let (eot_taken_tx, eot_taken) = mpsc::unbounded_channel();
    let mixer_thread = l4f_audio::mix_thread::MixThread::spawn(
        "voipc-mixer",
        VoiceMixer {
            inbox: mix_inbox,
            clock: l4f_audio::mix_thread::ArrivalClock::new(),
            sources: HashMap::new(),
            eot_taken: eot_taken_tx,
            is_deafened: state.is_deafened.clone(),
            user_volumes: user_volumes.clone(),
            user_fx: user_fx.clone(),
            source_levels: source_levels.clone(),
            spatial: spatial.clone(),
            master_volume: state.master_volume.clone(),
            voice_frames_played: voice_frames_played.clone(),
            voice_frames_lost: voice_frames_lost.clone(),
            voice_quality: voice_quality.clone(),
            app_handle: app_handle.clone(),
            is_voice: is_voice.clone(),
            #[cfg(not(target_os = "android"))]
            echo_reference: state.echo_reference.clone(),
            error_emitted: false,
            decode_log: None,
            source_log: None,
            test_frame: Vec::new(),
        },
        {
            let device = output_device_live.clone();
            let restart = playback_restart.clone();
            move |wake: &Arc<l4f_audio::mix_thread::MixWake>| {
                let name = device.lock().map(|d| d.clone()).unwrap_or_default();
                let (stream, producer) = l4f_audio::playback::start_playback(
                    name.as_deref(),
                    restart.clone(),
                    Some(wake.clone()),
                )?;
                let rate = stream.sample_rate();
                Ok((stream, producer, rate))
            }
        },
        playback_restart.clone(),
        Default::default(),
    )
    .map_err(|e| format!("could not start the voice mixer: {e}"))?;
    // The connection's task list ends it like the others: aborting this task
    // drops the thread's handle, which asks the thread to stop (it closes
    // its stream on the way out).
    let mixer_handle = tokio::spawn(async move {
        let _mixer = mixer_thread;
        std::future::pending::<()>().await
    });

    // Spawn background tasks. Sending and receiving media is all that
    // depends on the transport.
    let tunnel = conn.is_tunnel();
    let (udp_send_handle, video_send_handle, screen_audio_send_handle, datagram_in, video_in) =
        match &mut conn {
            Conn::Quic(quic) => {
                let connection = &quic.connection;
                (
                    tokio::spawn(datagram_sender_task(connection.clone(), voice_rx)),
                    tokio::spawn(video_stream_sender_task(connection.clone(), video_rx)),
                    tokio::spawn(datagram_sender_task(connection.clone(), screen_audio_rx)),
                    DatagramIn::Quic(connection.clone()),
                    VideoIn::quic(connection.clone()),
                )
            }
            Conn::Tunnel(lanes) => (
                tokio::spawn(tunnel_datagram_task(lanes.datagrams.clone(), voice_rx)),
                tokio::spawn(tunnel_video_task(lanes.video.clone(), video_rx)),
                tokio::spawn(tunnel_datagram_task(
                    lanes.datagrams.clone(),
                    screen_audio_rx,
                )),
                DatagramIn::Tunnel(lanes.datagrams_in.take().expect("taken once")),
                VideoIn::Tunnel(lanes.video_in.take().expect("taken once")),
            ),
        };
    // The share being watched may come from a media edge the relay sends us to (1.15):
    // its frames join the relay's in the receiver tasks, and the edge task watches the
    // link by the frames that decrypt there.
    let edge_view::Pipes {
        out: edge_out,
        gen: edge_gen,
        video_in: edge_video_in,
        datagrams_in: edge_datagrams_in,
    } = edge_view::Pipes::new(watching_user_id_shared.clone());
    let last_good_frame_ms = Arc::new(AtomicU64::new(0));
    let (edge_cmd, edge_cmd_rx) = mpsc::channel::<EdgeCmd>(32);
    let edge_handle = tokio::spawn(edge_view::run(
        edge_cmd_rx,
        edge_view::Ctx {
            tunnel,
            tcp_tx: tcp_tx.clone(),
            out: edge_out,
            gen: edge_gen,
            watching: watching_user_id_shared.clone(),
            last_good_frame_ms: last_good_frame_ms.clone(),
            emit: Box::new({
                let (app, server) = (app_handle.clone(), server.clone());
                move |sharer, host, state| {
                    emit_server(
                        &app,
                        &server,
                        "edge-view",
                        serde_json::json!({"sharer_user_id": sharer, "host": host, "state": state}),
                    )
                }
            }),
        },
    ));
    let files = Arc::new(crate::files::Files::new(
        Box::new({
            let (app, server) = (app_handle.clone(), server.clone());
            move |event, data| emit_server(&app, &server, event, data)
        }),
        Box::new({
            let app = app_handle.clone();
            move || {
                app.state::<AppState>()
                    .voice_server
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .is_some()
            }
        }),
        host.clone(),
        port,
        accept_invalid_certs,
        file_limits,
        emote_access,
        tcp_tx.clone(),
    ));
    let writer_handle = tokio::spawn(control_writer_task(
        control_send,
        tcp_rx,
        tcp_tx.queued.clone(),
    ));
    let gk = crate::gk_net::GkLink {
        app: app_handle.clone(),
        server: server.clone(),
        signal: signal.clone(),
        tcp_tx: tcp_tx.clone(),
        account: account.clone(),
        media_key: current_media_key.clone(),
        channel_id: current_channel_id.clone(),
        channels: channels_snapshot.clone(),
        is_voice: is_voice.clone(),
    };
    let gk_handle = tokio::spawn(crate::gk_net::gk_task(gk.clone()));
    let cx = ConnCtx {
        app: app_handle.clone(),
        server: server.clone(),
        own_user_id: user_id,
        media_key: current_media_key.clone(),
        channel_id: current_channel_id.clone(),
        signal: signal.clone(),
        tcp_tx: tcp_tx.clone(),
        screen_share_active: screen_share_active.clone(),
        watching_user_id: watching_user_id_shared.clone(),
        watching_codec: watching_codec.clone(),
        share_loss_ms: share_loss_ms.clone(),
        share_loss_tally: share_loss_tally.clone(),
        share_viewers: share_viewers.clone(),
        spatial: spatial.clone(),
        channels: channels_snapshot.clone(),
        is_voice: is_voice.clone(),
        voice_asked_at: voice_asked_at.clone(),
        transmitting: transmitting.clone(),
        account: account.clone(),
        files: files.clone(),
        edge_cmd,
        gk: gk.clone(),
        voice_quality: voice_quality.clone(),
    };
    let reader_handle = tokio::spawn(control_reader_task(control_recv, buf, cx));
    let live_handle = (proto >= LIVE_PATH_SINCE).then(|| {
        tokio::spawn(live_task(
            app_handle.clone(),
            server.clone(),
            signal.clone(),
            tcp_tx.clone(),
            is_voice.clone(),
            account.clone(),
        ))
    });
    if let Some(link) = &account {
        crate::account::after_connect(&app_handle, &address, link, &tcp_tx).await;
        tokio::spawn(crate::account::tick_task(gk.clone(), link.clone()));
    }
    let video_decode_handle = tokio::task::spawn_blocking({
        let app_handle = app_handle.clone();
        let watching_uid = watching_user_id_shared.clone();
        let watch_codec = watching_codec.clone();
        let video_res = screen_video_resolution.clone();
        let needs_kf = needs_keyframe.clone();
        let server = server.clone();
        move || {
            video_decode_render_task(
                video_decode_rx,
                app_handle,
                watching_uid,
                watch_codec,
                video_res,
                needs_kf,
                server,
            )
        }
    });

    let udp_recv_handle = tokio::spawn(datagram_receiver_task(
        datagram_in,
        edge_datagrams_in,
        tunnel,
        app_handle.clone(),
        mix_in,
        eot_taken,
        screen_audio_recv_count.clone(),
        current_media_key.clone(),
        current_channel_id.clone(),
        spatial.clone(),
        server.clone(),
        is_voice.clone(),
    ));
    let video_recv_handle = tokio::spawn(video_stream_receiver_task(
        video_in,
        edge_video_in,
        last_good_frame_ms,
        video_decode_tx,
        current_media_key.clone(),
        current_channel_id.clone(),
        screen_video_frames_received.clone(),
        screen_video_frames_dropped.clone(),
        screen_video_bytes_received.clone(),
        tcp_tx.clone(),
        watching_user_id_shared.clone(),
        needs_keyframe,
    ));

    // A ping every 10 s on the media path, either transport: its pong is
    // the latency display, and on the TCP fallback also the keepalive
    let latency_handle = tokio::spawn(latency_task(voice_tx.clone(), session_id));
    // Re-announce our position once a second while syncing it. The beacons
    // have their own sequence counter, their own nonce domain: it must never
    // be the voice one.
    let position_sequence = Arc::new(AtomicU32::new(0));
    let beacon_handle = tokio::spawn(position_beacon_task(
        spatial.clone(),
        voice_tx.clone(),
        current_media_key.clone(),
        session_id,
        current_channel_id.clone(),
        position_sequence.clone(),
    ));
    // Our own uplink's congestion, which viewer reports cannot see. QUIC's
    // path statistics only: over the TCP fallback a congested uplink shows as
    // backpressure on video_tx, which the encoder reads as loss.
    let congestion_handle = match &conn {
        Conn::Quic(quic) => Some(tokio::spawn(congestion_task(
            quic.connection.clone(),
            screen_share_active.clone(),
            share_loss_ms.clone(),
        ))),
        Conn::Tunnel(_) => None,
    };

    // No PTT reset here any more: the holds belong to the voice connection,
    // and another server connecting must not drop them. They are released
    // where voice ends instead (`release_holds`).

    // Store the active connection
    let tcp = tcp_tx.clone();
    // A provider's sign-in only knows now who it is
    let username = account
        .as_ref()
        .map_or(username, |link| link.session().name().to_string());
    let connection = ActiveConnection {
        account: account.clone(),
        guest_may_share,
        files,
        user_id,
        username,
        server_address: address.clone(),
        session_id,
        is_muted: state.is_muted.clone(),
        is_deafened: state.is_deafened.clone(),
        signal,
        is_voice,
        voice_asked_at,
        tcp_tx,
        voice_tx,
        video_tx,
        screen_audio_tx,
        conn,
        tasks: [
            writer_handle,
            reader_handle,
            udp_send_handle,
            video_send_handle,
            screen_audio_send_handle,
            udp_recv_handle,
            video_recv_handle,
            video_decode_handle,
            mixer_handle,
            latency_handle,
            beacon_handle,
            edge_handle,
            gk_handle,
        ]
        .into_iter()
        .chain(congestion_handle)
        .chain(live_handle)
        .collect(),
        transmitting,
        capture_task: None,
        voice_sequence: Arc::new(AtomicU32::new(0)),
        voice_frames_played,
        voice_frames_lost,
        voice_quality,
        output_device_live,
        playback_restart,
        is_screen_sharing: false,
        screen_share_codec: voipc_protocol::types::VideoCodec::H264,
        screen_capture_task: None,
        screen_share_active,
        keyframe_requested: Arc::new(AtomicBool::new(false)),
        share_loss_ms,
        share_loss_tally,
        share_viewers,
        share_preview: Arc::new(AtomicBool::new(false)),
        watching_user_id: None,
        watching_user_id_shared,
        capture_session: None,
        screen_audio_enabled,
        screen_audio_send_count,
        screen_audio_recv_count,
        screen_video_frames_sent,
        screen_video_bytes_sent,
        screen_video_frames_received,
        screen_video_frames_dropped,
        screen_video_bytes_received,
        screen_video_resolution,
        current_media_key,
        current_channel_id,
        voice_mode: state.voice_mode.clone(),
        vad_threshold_db: state.vad_threshold_db.clone(),
        current_audio_level: Arc::new(AtomicI32::new(-9600)),
        noise_suppression: state.noise_suppression.clone(),
        user_volumes,
        user_fx,
        source_levels,
        spatial,
        channels: channels_snapshot,
    };
    let may_share = connection.may_share();

    state
        .connections
        .write()
        .await
        .insert(address.clone(), connection);

    // Notify server of our mute/deafen state
    if state.is_muted.load(Ordering::Relaxed) {
        let _ = send_tcp_message(&tcp, &ClientMessage::SetMuted { muted: true }).await;
    }
    if state.is_deafened.load(Ordering::Relaxed) {
        let _ = send_tcp_message(&tcp, &ClientMessage::SetDeafened { deafened: true }).await;
    }
    // ...and whether we answer requests for recent chat, so the people here
    // can see who asking would reach. A switch that does not count here reads as
    // off: the relay is not told it is on.
    let enabled = state.config().share_channel_history && may_share;
    let _ = send_tcp_message(&tcp, &ClientMessage::SetHistorySharing { enabled }).await;

    Ok(user_id)
}

pub(crate) fn parse_address(address: &str) -> Result<(String, u16), String> {
    let (host, port_str) = if address.starts_with('[') {
        // IPv6: [::1]:9987
        let bracket_end = address
            .find("]:")
            .ok_or("Invalid IPv6 address format, expected [host]:port")?;
        let host = &address[1..bracket_end];
        let port_str = &address[bracket_end + 2..];
        (host.to_string(), port_str)
    } else {
        let parts: Vec<&str> = address.rsplitn(2, ':').collect();
        if parts.len() != 2 {
            return Err("Invalid address format, expected host:port".into());
        }
        // `::1:9987` would be host `::1`, port 9987 — or host `:`, port 1
        if parts[1].contains(':') {
            return Err("An IPv6 address needs brackets: [host]:port".into());
        }
        (parts[1].to_string(), parts[0])
    };
    let port: u16 = port_str
        .parse()
        .map_err(|_| "Invalid port number".to_string())?;
    if host.is_empty() {
        return Err("Host cannot be empty".into());
    }
    Ok((host, port))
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
        is_voice,
        transmitting,
        gk,
        ..
    } = cx;
    let server: &str = &cx.server;
    let account = cx.account.as_deref();
    let voice_quality: &VoiceQuality = &cx.voice_quality;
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
        ServerMessage::ServerShutdown { reason } => {
            // The UI shows the call gone at once: so does the capture, without waiting for
            // the link to close or the reconnect's first step (dive 6 F4)
            leave_voice(app_handle, server, is_voice, transmitting).await;
            emit_lost(app_handle, server, format!("Server shutdown: {}", reason));
        }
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
        } => share::on_watching_screen_share(cx, sharer_user_id, codec).await,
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
        ServerMessage::PreKeysLow { .. } => {
            // The relay has handed out most of our one-time pre-keys
            let more = {
                let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                sig.stores.as_mut().map(|s| {
                    voipc_crypto::prekey::more_prekeys(s, voipc_crypto::prekey::PREKEY_REFILL_COUNT)
                })
            };
            match more {
                Some(Ok(prekeys)) => {
                    let _ = tcp_tx.send(&ClientMessage::UploadPreKeys { prekeys });
                }
                Some(Err(e)) => warn!("could not make more pre-keys: {e}"),
                None => {}
            }
        }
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
        ServerMessage::Disconnected { reason } => {
            // The server closes the socket next; the UI must not auto-reconnect
            info!("disconnected by server: {}", reason);
            emit_server(
                app_handle,
                server,
                "server-disconnected",
                serde_json::json!({"reason": reason}),
            );
        }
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
        ServerMessage::Account(reply) => match account {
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
        },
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
        ServerMessage::VoiceLossSummary {
            uplink_permille,
            listeners,
            lossy_listeners,
            worst_downlink_permille,
        } => {
            // Our voice's last second as the relay saw it: burst protection on while a
            // path is lossy, and the uplink figure (protocol 27)
            let report = l4f_audio::encoder::LossReport {
                uplink_permille: uplink_permille.min(1000),
                listeners,
                lossy_listeners: lossy_listeners.min(listeners),
                worst_downlink_permille: worst_downlink_permille.min(1000),
            };
            voice_quality.on_summary(report, screenshare::epoch_ms());
        }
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

/// Whether someone listed in `channel` is asked for a bundle now. On the live path sessions
/// open when there is something to say, and a list of General costs nothing: only a room
/// we stand in has a key dance to do.
fn asks_bundles(live: bool, channel: u32, own_room: u32) -> bool {
    !live || (channel == own_room && own_room != 0)
}

/// Whether a history ask for a channel goes sealed, as a direct message (plan 2k: the
/// history hand-off, DM path), where the new-member wait lets it: on the live path, in a text
/// channel, and in a voice room under the group key (`gk_on`), where no sender key comes for
/// the old ask to wait on and no bundle was asked at the join. Elsewhere plain frames ask.
/// The browser's `historyAskSealed`.
fn history_goes_sealed(live: bool, text: bool, gk_on: bool) -> bool {
    live && (text || gk_on)
}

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
