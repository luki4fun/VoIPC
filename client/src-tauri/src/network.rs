use std::collections::{HashMap, HashSet, VecDeque};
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
    encrypt_group, encrypt_pairwise, with_keys, ActiveConnection, AppState, LossTally,
    PendingTarget, SdkEvent, SignalState,
};
use crate::screenshare;
use crate::transport::CONNECT_TIMEOUT;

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

    // Voice quality stats (read by the get_voice_stats command)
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
    // What the connection bars show, and our voice's burst protection (the reader takes
    // the relay's VoiceLossSummary into it)
    let voice_quality = Arc::new(VoiceQuality::default());
    let reader_handle = tokio::spawn(control_reader_task(
        control_recv,
        buf,
        app_handle.clone(),
        current_media_key.clone(),
        current_channel_id.clone(),
        signal.clone(),
        tcp_tx.clone(),
        user_id,
        screen_share_active.clone(),
        watching_user_id_shared.clone(),
        watching_codec.clone(),
        share_loss_ms.clone(),
        share_loss_tally.clone(),
        share_viewers.clone(),
        spatial.clone(),
        channels_snapshot.clone(),
        server.clone(),
        is_voice.clone(),
        voice_asked_at.clone(),
        transmitting.clone(),
        account.clone(),
        files.clone(),
        edge_cmd,
        gk.clone(),
        voice_quality.clone(),
    ));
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
static QUITTING: AtomicBool = AtomicBool::new(false);

/// The link to `server` ended without our asking: the page says so and reconnects. Not while
/// the app quits (`quit_all`).
fn emit_lost(app: &tauri::AppHandle, server: &str, reason: impl Into<String>) {
    lost_unless(&QUITTING, server, reason.into(), |payload| {
        emit_server(app, server, "connection-lost", payload)
    });
}

/// `tell` the page a link is lost, unless the app is `quitting`.
fn lost_unless(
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
async fn all_within(mut jobs: tokio::task::JoinSet<()>, within: std::time::Duration) -> bool {
    tokio::time::timeout(within, async { while jobs.join_next().await.is_some() {} })
        .await
        .is_ok()
}

/// Posts that waited for a check, a person's answer or the pins go with the connection, and
/// they showed as sent. By name: the page has forgotten this connection's ids by now.
fn tell_undelivered(app: &tauri::AppHandle, server: &str, connection: &ActiveConnection) {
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
fn keep_sessions(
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
fn keep_pins_and_floors(state: &AppState, server: &str, connection: &ActiveConnection) {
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

/// Forget that `server` holds voice, if it does. Returns whether it did.
fn clear_voice(state: &AppState, server: &str) -> bool {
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
fn end_screen_share(c: &mut ActiveConnection) -> bool {
    c.screen_share_active.store(false, Ordering::Relaxed);
    c.screen_capture_task = None;
    c.capture_session = None;
    c.watching_user_id = None;
    std::mem::replace(&mut c.is_screen_sharing, false)
}

/// How we hear each person, on a connection leaving voice: a user id is somebody
/// else next time. The mixer's stores forget them at this point too (`clearMixer`),
/// so someone left silent here would stay so with the UI at 100%. Not on a move
/// between this server's rooms. `audio.attach` does the same in the browser.
fn forget_people(c: &ActiveConnection) {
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
async fn claim_voice(app: &tauri::AppHandle, server: &str, is_voice: &Arc<AtomicBool>) {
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
        if other.watching_user_id_shared.swap(0, Ordering::Relaxed) != 0 {
            let _ = send_tcp_message(&other.tcp_tx, &ClientMessage::StopWatchingScreenShare).await;
        }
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
        crate::commands::settle_ptt_mic(&state, app.clone()).await;
    });
}

/// This connection is in no voice channel any more — its server confirmed
/// channel 0 (the leave we asked for, a kick, an admin move), or the link
/// died. The microphone closes whatever held it open: a voice-activated
/// capture would otherwise go on sending into nowhere.
async fn leave_voice(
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
const VOICE_ASK_TTL_MS: u64 = 10_000;

/// We are about to ask this connection's server for a voice seat. Called
/// before the request goes out, so the answer cannot beat it.
/// Asks for a voice seat not answered yet, oldest first: one ask a seat, so two joins
/// clicked within one round trip both land (the browser keeps the same list, session.ts).
/// Since dive 6 F7 a move on the connection that carries the call needs an ask as well, and
/// one slot spent by the first seat refused the second (review F7-R1).
pub type VoiceAsks = std::sync::Mutex<std::collections::VecDeque<u64>>;

/// A handful is all a person clicks within the ask's life.
const VOICE_ASKS_MOST: usize = 8;

pub fn ask_voice(asked_at: &VoiceAsks) {
    let mut asks = asked_at.lock().unwrap_or_else(PoisonError::into_inner);
    asks.push_back(screenshare::epoch_ms().max(1));
    while asks.len() > VOICE_ASKS_MOST {
        asks.pop_front();
    }
}

/// Whether a voice seat the server just gave us was asked for, spending the
/// ask: one ask pays for one seat.
fn take_voice_ask(asked_at: &VoiceAsks) -> bool {
    let now = screenshare::epoch_ms();
    let mut asks = asked_at.lock().unwrap_or_else(PoisonError::into_inner);
    while asks.front().is_some_and(|t| !voice_ask_fresh(*t, now)) {
        asks.pop_front();
    }
    asks.pop_front().is_some()
}

fn voice_ask_fresh(asked_at: u64, now: u64) -> bool {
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
fn seat_wants_ask(channel_id: u32, current: u32, holds_voice: bool) -> bool {
    channel_id != 0 && !(holds_voice && channel_id == current)
}

/// Send a client message over the control stream.
/// Why a connect attempt ended without a session: a relay of an older
/// protocol that named the one to speak instead (1.6), or anything else.
pub(crate) enum Refusal {
    Older { protocol: u32, version: String },
    Failed(String),
}

impl From<String> for Refusal {
    fn from(e: String) -> Self {
        Refusal::Failed(e)
    }
}

impl From<&str> for Refusal {
    fn from(e: &str) -> Self {
        Refusal::Failed(e.into())
    }
}

/// A refusal on the first try (at our own protocol) by a relay whose
/// protocol this app still speaks.
pub(crate) fn older_relay(msg: &ServerMessage, proto: u32) -> Option<Refusal> {
    match msg {
        ServerMessage::Refused {
            code: REFUSED_VERSION,
            server_protocol,
            server_version,
            ..
        } if proto == PROTOCOL_VERSION
            && (OLDEST_RELAY_PROTOCOL..PROTOCOL_VERSION).contains(server_protocol) =>
        {
            Some(Refusal::Older {
                protocol: *server_protocol,
                version: server_version.clone(),
            })
        }
        _ => None,
    }
}

/// A guest's `Authenticate`, and the relay's answer.
#[allow(clippy::too_many_arguments)]
async fn guest_sign_in<S: AsyncWrite + Unpin, R: AsyncRead + Unpin>(
    app_handle: &tauri::AppHandle,
    address: &str,
    username: &str,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    control_send: &mut S,
    control_recv: &mut R,
    buf: &mut BytesMut,
    proto: u32,
) -> Result<(u32, u32, Option<FileLimits>, Option<EmoteAccess>, bool), Refusal> {
    let (identity_key, prekey_bundle) = {
        let bundle = init_signal(signal, &voipc_crypto::generate_identity_key_pair())?;
        (Some(bundle.identity_key.clone()), Some(bundle))
    };
    let auth_msg = ClientMessage::Authenticate {
        username: username.to_string(),
        protocol_version: proto,
        app_version: APP_VERSION.to_string(),
        identity_key,
        prekey_bundle,
        account: None,
    };
    // Authenticate has one shape at every protocol (COMPATIBILITY.md §1)
    let data = encode_client_msg(&auth_msg).map_err(|e| format!("Failed to encode auth: {}", e))?;
    control_send
        .write_all(&data)
        .await
        .map_err(|e| format!("Failed to send auth: {}", e))?;

    // Read until we get the Authenticated or AuthError response
    loop {
        let n = tokio::time::timeout(CONNECT_TIMEOUT, control_recv.read_buf(buf))
            .await
            .map_err(|_| "Timed out waiting for the authentication response".to_string())?
            .map_err(|e| format!("Failed to read auth response: {}", e))?;

        if n == 0 {
            return Err("Server closed connection during authentication".into());
        }

        // Every frame that has arrived, not just the first
        while let Some(payload) =
            try_decode_frame(buf).map_err(|e| format!("Frame decode error: {}", e))?
        {
            let msg = decode_server_msg_from(&payload, proto)
                .map_err(|e| format!("Failed to decode response: {}", e))?;

            match msg {
                ServerMessage::Authenticated {
                    user_id,
                    session_id,
                    accounts,
                    files,
                    emotes,
                    ..
                } => {
                    // A guest holds no privileges, so where there are accounts their
                    // switch does not count.
                    let may_share = may_share_history(proto, accounts.is_some(), None);
                    emit_server(
                        app_handle,
                        address,
                        "share-right",
                        serde_json::json!({ "may": may_share }),
                    );
                    // A guest on a relay with accounts: the UI can offer one.
                    if let Some(accounts) = accounts {
                        emit_server(app_handle, address, "relay-accounts", accounts);
                    }
                    // What a guest keeps of the group key goes by the address it dialled: the
                    // relay id a relay names to a guest is its own word
                    signal
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .gk
                        .set_scope((address.to_string(), None));
                    return Ok((user_id, session_id, files, emotes, may_share));
                }
                ServerMessage::AuthError { reason } => {
                    return Err(format!("Authentication failed: {}", reason).into());
                }
                ServerMessage::Refused { ref text, .. } => {
                    if let Some(older) = older_relay(&msg, proto) {
                        return Err(older);
                    }
                    note_refusal(app_handle, address, &msg);
                    return Err(text.clone().into());
                }
                ServerMessage::AuthStep(AuthStep::AccountRequired { .. }) => {
                    return Err(crate::account::ACCOUNT_REQUIRED.into());
                }
                other => {
                    warn!("unexpected message during auth: {:?}", other);
                }
            }
        }
    }
}

/// The control stream's queue, and the protocol the relay at its end speaks:
/// an older relay gets its own shapes (`voipc_protocol::compat`, 1.6).
#[derive(Clone)]
pub struct ControlTx {
    tx: mpsc::UnboundedSender<Vec<u8>>,
    proto: u32,
    /// Frames queued and not yet written: `drained`.
    queued: Arc<AtomicUsize>,
}

impl ControlTx {
    pub fn new(tx: mpsc::UnboundedSender<Vec<u8>>, proto: u32) -> Self {
        Self {
            tx,
            proto,
            queued: Arc::default(),
        }
    }

    pub fn proto(&self) -> u32 {
        self.proto
    }

    /// The connection's writer has gone.
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }

    /// Everything queued so far is on its way. A key job waits for this between frames, so
    /// a seat or a post queued behind it waits for one key frame at most, with no lanes.
    pub async fn drained(&self) {
        while self.queued.load(Ordering::Relaxed) > 0 && !self.is_closed() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    /// Done when the connection's writer has gone.
    #[cfg(not(target_os = "android"))]
    pub async fn closed(&self) {
        self.tx.closed().await
    }

    /// Queues `msg`, one entry per frame so the pacer counts what the relay
    /// does. A message the relay's protocol lacks is refused here.
    pub fn send(&self, msg: &ClientMessage) -> Result<(), String> {
        let frames = encode_client_msg_for(msg, self.proto).map_err(|e| {
            warn!("not sent: {e}");
            format!("Failed to encode message: {e}")
        })?;
        for frame in frames {
            self.queued.fetch_add(1, Ordering::Relaxed);
            self.tx
                .send(frame)
                .map_err(|_| "TCP send channel closed".to_string())?;
        }
        Ok(())
    }
}

/// `send_tcp_message` for a caller that is not async; a failure is a closed
/// connection, which its reader reports.
pub fn send_tcp_message_sync(tcp_tx: &ControlTx, msg: &ClientMessage) {
    let _ = tcp_tx.send(msg);
}

pub async fn send_tcp_message(tcp_tx: &ControlTx, msg: &ClientMessage) -> Result<(), String> {
    // Never waits: the queue is unbounded and the pacer downstream is what
    // decides when this actually goes out. Still `async` because every caller
    // is, and because what it does is send a message over a network.
    tcp_tx.send(msg)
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

/// Paces our control messages to just under what the server accepts.
///
/// The server charges a token per frame before it decodes one, and a frame
/// that cannot pay is dropped — silently, because answering a flood is one
/// more message going out. An honest client can reach that rate without
/// meaning any harm: arriving on a busy server is a pre-key bundle request per
/// person, then a sender key per person per channel. What it loses there is
/// exactly what it cannot afford to lose — a key that never arrives is a
/// member who cannot read the channel, with nothing on screen to say why.
///
/// So the budget is known at both ends (`CONTROL_MSGS_PER_SEC`) and we stay
/// under it: a burst goes out at once, and the rest waits its turn in the
/// queue that already exists between the app and this task.
struct ControlPacer {
    tokens: f64,
    last: tokio::time::Instant,
}

impl ControlPacer {
    /// Four fifths of what the server allows. The fifth is for the difference
    /// between two clocks and for the keepalives we do not count here.
    const RATE: f64 = voipc_protocol::codec::CONTROL_MSGS_PER_SEC as f64 * 0.8;

    fn new(now: tokio::time::Instant) -> Self {
        Self {
            tokens: Self::RATE,
            last: now,
        }
    }

    /// Take a token for one message and say how long it has to wait for it.
    /// Pure, so the arithmetic is checkable without a clock.
    fn take(&mut self, now: tokio::time::Instant) -> std::time::Duration {
        let elapsed = now.duration_since(self.last).as_secs_f64();
        self.tokens = (self.tokens + elapsed * Self::RATE).min(Self::RATE);
        self.last = now;
        let wait = if self.tokens < 1.0 {
            let deficit = 1.0 - self.tokens;
            self.tokens = 1.0;
            self.last = now + std::time::Duration::from_secs_f64(deficit / Self::RATE);
            std::time::Duration::from_secs_f64(deficit / Self::RATE)
        } else {
            std::time::Duration::ZERO
        };
        self.tokens -= 1.0;
        wait
    }

    /// Wait until one more message may go out.
    async fn acquire(&mut self) {
        let wait = self.take(tokio::time::Instant::now());
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

/// Control writer task: sends encoded messages from the channel to the control
/// stream, at a rate the server will accept (see `ControlPacer`).
async fn control_writer_task<W: AsyncWrite + Unpin>(
    mut write_half: W,
    mut rx: mpsc::UnboundedReceiver<Vec<u8>>,
    queued: Arc<AtomicUsize>,
) {
    let mut pacer = ControlPacer::new(tokio::time::Instant::now());
    while let Some(data) = rx.recv().await {
        pacer.acquire().await;
        if let Err(e) = write_half.write_all(&data).await {
            error!("control write error: {}", e);
            break;
        }
        queued.fetch_sub(1, Ordering::Relaxed);
    }
    info!("control writer task ended");
}

/// Control reader task: reads server messages, handles E2E encryption
/// orchestration, and emits Tauri events to the frontend. A dead link shows
/// up here as a read error: QUIC's idle timeout (30 s without acks) closes
/// the connection even when the OS never reports anything (roam, sleep).
#[allow(clippy::too_many_arguments)]
async fn control_reader_task<R: AsyncRead + Unpin>(
    mut read_half: R,
    mut buf: BytesMut,
    app_handle: tauri::AppHandle,
    media_key: Arc<std::sync::Mutex<MediaKeyRing>>,
    channel_id: Arc<AtomicU32>,
    signal: Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: ControlTx,
    own_user_id: u32,
    screen_share_active: Arc<AtomicBool>,
    watching_user_id_shared: Arc<AtomicU32>,
    watching_codec: Arc<AtomicU8>,
    share_loss_ms: Arc<AtomicU64>,
    share_loss_tally: Arc<std::sync::Mutex<LossTally>>,
    share_viewers: Arc<AtomicU32>,
    spatial: Arc<std::sync::Mutex<crate::app_state::SpatialState>>,
    channels_snapshot: Arc<std::sync::Mutex<Vec<ChannelInfo>>>,
    server: Arc<str>,
    is_voice: Arc<AtomicBool>,
    voice_asked_at: Arc<VoiceAsks>,
    transmitting: Arc<AtomicBool>,
    account: Option<Arc<crate::account::AccountLink>>,
    files: Arc<crate::files::Files>,
    edge_cmd: mpsc::Sender<EdgeCmd>,
    gk: crate::gk_net::GkLink,
    voice_quality: Arc<VoiceQuality>,
) {
    let mut inbound = Inbound::new(std::time::Instant::now());
    // What waits for the pages of pins (`voipc_crypto::waits_for_pins`), in order
    let mut pin_held = VecDeque::<ServerMessage>::new();
    'read: loop {
        match read_half.read_buf(&mut buf).await {
            Ok(0) => {
                info!("server closed the control stream");
                emit_lost(&app_handle, &server, "Server closed connection");
                break;
            }
            Ok(_) => {}
            Err(e) => {
                error!("control read error: {}", e);
                emit_lost(&app_handle, &server, e.to_string());
                break;
            }
        }

        loop {
            match try_decode_frame(&mut buf) {
                Ok(Some(payload)) => match decode_server_msg_from(&payload, tcp_tx.proto())
                    // The frame after `Authenticated` says whether this relay keys groups
                    .inspect(|msg| {
                        signal
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .gk
                            .first_frame(msg)
                    }) {
                    Ok(_) if !inbound.take(std::time::Instant::now()) => {
                        warn!("server sent more than the inbound budget; disconnecting");
                        emit_lost(&app_handle, &server, "This server is flooding the app");
                        break 'read;
                    }
                    Ok(msg) if crate::files::is_file_message(&msg) => files.on_message(msg),
                    Ok(msg)
                        if signal
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .channels
                            .live_holds_frame(&msg) =>
                    {
                        if pin_held.len() >= voipc_crypto::channel_state::PIN_HELD_MOST {
                            pin_held.pop_front();
                        }
                        pin_held.push_back(msg);
                    }
                    Ok(msg) => {
                        let mut due = VecDeque::from([msg]);
                        while let Some(msg) = due.pop_front() {
                            handle_server_message(
                                msg,
                                &app_handle,
                                &media_key,
                                &channel_id,
                                &signal,
                                &tcp_tx,
                                own_user_id,
                                &screen_share_active,
                                &watching_user_id_shared,
                                &watching_codec,
                                &share_loss_ms,
                                &share_loss_tally,
                                &share_viewers,
                                &spatial,
                                &channels_snapshot,
                                &server,
                                &is_voice,
                                &voice_asked_at,
                                &transmitting,
                                account.as_deref(),
                                &edge_cmd,
                                &gk,
                                &voice_quality,
                            )
                            .await;
                            crate::account::check_seen(
                                &app_handle,
                                &server,
                                account.as_deref(),
                                &signal,
                                &tcp_tx,
                            )
                            .await;
                            drain_ready_dms(&signal, &tcp_tx, (&app_handle, &server)).await;
                            let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                            // A session a queued ask waited for may have come up
                            if sig.channels.live_has_work() {
                                sig.live_wake.notify_one();
                            }
                            // The pages came in: what waited for them, after the key frames
                            if !pin_held.is_empty() && !sig.channels.live_pins_out() {
                                due.append(&mut pin_held);
                            }
                        }
                    }
                    Err(e) => warn!("failed to decode server message: {}", e),
                },
                Ok(None) => break,
                Err(e) => {
                    // The bad length prefix is never consumed; reading on
                    // would only grow `buf` forever. Treat as a dead link.
                    error!("frame decode error: {}", e);
                    emit_lost(&app_handle, &server, format!("Protocol error: {}", e));
                    break 'read;
                }
            }
        }
    }
    // A dead link is not a call: the UI stops treating this server as the
    // voice one on `connection-lost`, and so does everything here.
    leave_voice(&app_handle, &server, &is_voice, &transmitting).await;
    files.close();
    info!("control reader task ended");
}

/// Control messages a server may send per second, sustained, and in one
/// burst. A real relay sends a few dozen a second at its busiest (a big
/// channel's join churn, a kept-log catch-up). Nearly every message becomes an
/// event on the webview's one thread, so a relay that sends them at line rate
/// freezes the window — Disconnect button included — while the call on another
/// server plays on. It is cut off instead (H4-21).
const INBOUND_PER_SEC: f64 = 1000.0;
const INBOUND_BURST: f64 = 5000.0;

/// A token bucket over one connection's control messages.
struct Inbound {
    tokens: f64,
    at: std::time::Instant,
}

impl Inbound {
    fn new(now: std::time::Instant) -> Self {
        Self {
            tokens: INBOUND_BURST,
            at: now,
        }
    }

    /// Take one message; false once the server has outrun the budget.
    fn take(&mut self, now: std::time::Instant) -> bool {
        let refill = now.saturating_duration_since(self.at).as_secs_f64() * INBOUND_PER_SEC;
        self.tokens = (self.tokens + refill).min(INBOUND_BURST);
        self.at = now;
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}

/// Replace the cached channel list.
fn set_channels(cache: &Arc<std::sync::Mutex<Vec<ChannelInfo>>>, channels: Vec<ChannelInfo>) {
    if let Ok(mut list) = cache.lock() {
        *list = channels;
    }
}

/// Insert or replace one channel in the cache.
fn upsert_channel(cache: &Arc<std::sync::Mutex<Vec<ChannelInfo>>>, channel: ChannelInfo) {
    if let Ok(mut list) = cache.lock() {
        match list.iter_mut().find(|c| c.channel_id == channel.channel_id) {
            Some(existing) => *existing = channel,
            None => list.push(channel),
        }
    }
}

/// A channel switch: drop the old room and take on the new channel's mode.
/// Mirrors `AudioEngine.onChannelChanged` in the browser backend — a layout
/// (and our own sharing) belongs to the channel it was made in, even when the
/// next channel happens to have the same mode.
fn on_channel_changed(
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
fn disarm_spatial(spatial: &std::sync::Mutex<crate::app_state::SpatialState>) -> bool {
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

/// The members of a roster we would ask for recent chat, picked by
/// `voipc_crypto::history_sources` — this only turns rosters into the pairs it
/// asks for. An empty answer means nobody here shares, and nothing is sent.
fn history_sources_of(users: &[UserInfo], own_user_id: u32) -> HashSet<u32> {
    let pairs: Vec<(u32, bool)> = users
        .iter()
        .map(|u| (u.user_id, u.shares_history))
        .collect();
    voipc_crypto::history_sources(&pairs, own_user_id)
}

/// Whether a channel id names a text channel, according to the list the
/// server sent. Unknown ids read as "not text", which is the safe way round:
/// the voice path is what every existing channel takes.
fn is_text_channel(cache: &Arc<std::sync::Mutex<Vec<ChannelInfo>>>, channel_id: u32) -> bool {
    cache
        .lock()
        .ok()
        .map(|list| list.iter().any(|c| c.channel_id == channel_id && c.text))
        .unwrap_or(false)
}

/// Point the mixer at the proximity mode of the channel we are in. Leaving a
/// proximity channel drops every placement, so a stale layout can never leak
/// into the next channel.
fn apply_channel_proximity(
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

/// A refused connection's facts, for the "update" panel: which version the
/// server runs and which one we do (`update-needed`).
pub(crate) fn note_refusal(app: &tauri::AppHandle, server: &str, msg: &ServerMessage) {
    if let ServerMessage::Refused {
        code,
        server_protocol,
        server_version,
        ..
    } = msg
    {
        emit_server(
            app,
            server,
            "update-needed",
            serde_json::json!({
                "code": code,
                "server_protocol": server_protocol,
                "server_version": server_version,
                "our_protocol": PROTOCOL_VERSION,
                "our_version": APP_VERSION,
            }),
        );
    }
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
async fn handle_server_message(
    msg: ServerMessage,
    app_handle: &tauri::AppHandle,
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    channel_id_store: &Arc<AtomicU32>,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: &ControlTx,
    own_user_id: u32,
    screen_share_active: &Arc<AtomicBool>,
    watching_user_id_shared: &Arc<AtomicU32>,
    watching_codec: &Arc<AtomicU8>,
    share_loss_ms: &Arc<AtomicU64>,
    share_loss_tally: &Arc<std::sync::Mutex<LossTally>>,
    share_viewers: &AtomicU32,
    spatial: &Arc<std::sync::Mutex<crate::app_state::SpatialState>>,
    channels_snapshot: &Arc<std::sync::Mutex<Vec<ChannelInfo>>>,
    server: &str,
    is_voice: &Arc<AtomicBool>,
    voice_asked_at: &VoiceAsks,
    transmitting: &Arc<AtomicBool>,
    account: Option<&crate::account::AccountLink>,
    edge_cmd: &mpsc::Sender<EdgeCmd>,
    gk: &crate::gk_net::GkLink,
    voice_quality: &VoiceQuality,
) {
    // Everything a game hears about comes from the voice connection only: a
    // user id here means nothing on the server the game is playing on.
    let in_voice = || is_voice.load(Ordering::Relaxed);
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
    match msg {
        ServerMessage::VideoLossReported {
            viewer_user_id,
            frames_dropped,
            frames_received,
        } => {
            // A viewer lost frames. Only a majority of the current viewers
            // steps the encoder down (screenshare::FrameProcessor::adapt) — one
            // viewer on a bad link is that viewer's problem, not the share's.
            if frames_dropped > 0 {
                let now = screenshare::epoch_ms();
                let mut tally = share_loss_tally
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                tally.reports.insert(viewer_user_id, now);
                tally
                    .reports
                    .retain(|_, at| now.saturating_sub(*at) < LOSS_REPORT_TTL_MS);
                let (reporters, viewers) =
                    (tally.reports.len(), share_viewers.load(Ordering::Relaxed));
                drop(tally);
                if majority_reached(reporters, viewers) {
                    share_loss_ms.store(now, Ordering::Relaxed);
                }
                info!(
                    viewer_user_id,
                    frames_dropped,
                    frames_received,
                    reporters,
                    viewers,
                    "viewer reported frame loss"
                );
            }
        }
        ServerMessage::ChannelLayout {
            categories,
            channels,
        } => {
            emit_server(
                app_handle,
                server,
                "channel-layout",
                serde_json::json!({ "categories": categories, "channels": channels }),
            );
        }
        ServerMessage::Profiles { profiles } => {
            emit_server(app_handle, server, "profiles", &profiles);
        }
        ServerMessage::ProfilePicture { hash, image } => {
            emit_server(
                app_handle,
                server,
                "profile-picture",
                serde_json::json!({ "hash": hash, "image": image }),
            );
        }
        ServerMessage::ServerProfile {
            name,
            description,
            icon,
        } => {
            emit_server(
                app_handle,
                server,
                "server-profile",
                serde_json::json!({ "name": name, "description": description, "icon": icon }),
            );
        }
        ServerMessage::MentionPower { user_ids, on } => {
            emit_server(
                app_handle,
                server,
                "mention-power",
                serde_json::json!({ "user_ids": user_ids, "on": on }),
            );
        }
        ServerMessage::Restrictions { list } => {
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
        ServerMessage::ChatMods { mods } => {
            emit_server(
                app_handle,
                server,
                "chat-mods",
                serde_json::json!({ "mods": mods }),
            );
        }
        ServerMessage::PostsHidden { marks } => {
            emit_server(
                app_handle,
                server,
                "posts-hidden",
                serde_json::json!({ "marks": marks }),
            );
        }
        ServerMessage::ReportTakers { takers } => {
            if let Some(link) = account {
                link.session().note_takers(&takers);
            }
            emit_server(
                app_handle,
                server,
                "report-takers",
                serde_json::json!({ "takers": takers }),
            );
        }
        ServerMessage::MyBadges { badges } => {
            emit_server(app_handle, server, "my-badges", &badges);
        }
        ServerMessage::GroupStyles { groups } => {
            emit_server(app_handle, server, "group-styles", &groups);
        }
        ServerMessage::ChannelList { channels } => {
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
        // A list too long for one frame. The front end hears it at its end, whole, so a reader
        // of `channel-list` needs to know of no frames.
        ServerMessage::ChannelListMore { channels, more } => {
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
        ServerMessage::UserList { channel_id, users } => {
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
                    distribute_sender_key_to_user(
                        channel_id,
                        uid,
                        own_user_id,
                        signal,
                        media_key,
                        tcp_tx,
                    )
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
        ServerMessage::UserJoined { ref user } => {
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
        ServerMessage::UserLeft {
            user_id,
            channel_id,
        } => {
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
                if user_id != own_user_id && channel_id == channel_id_store.load(Ordering::Relaxed)
                {
                    sig.channels.note_stale(channel_id);
                }
                left_our_room = user_id != own_user_id
                    && channel_id == channel_id_store.load(Ordering::Relaxed);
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
        ServerMessage::UserMuted { user_id, muted } => {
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
        ServerMessage::UserHistorySharing { user_id, enabled } => {
            emit_server(
                app_handle,
                server,
                "user-history-sharing",
                serde_json::json!({"user_id": user_id, "enabled": enabled}),
            );
        }
        ServerMessage::UserDeafened { user_id, deafened } => {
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
        ServerMessage::ChannelCreated { channel } => {
            upsert_channel(channels_snapshot, channel.clone());
            emit_server(app_handle, server, "channel-created", &channel);
        }
        ServerMessage::UserUpdated { user } => {
            emit_server(app_handle, server, "user-updated", user);
        }
        ServerMessage::ListenOnly { channel_id, on } => {
            emit_server(
                app_handle,
                server,
                "listen-only",
                serde_json::json!({"channel_id": channel_id, "on": on}),
            );
        }
        ServerMessage::ChannelDeleted { channel_id } => {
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
        ServerMessage::ChannelError { reason } => {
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
        ServerMessage::ChannelUpdated { channel } => {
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
        ServerMessage::Kicked { channel_id, reason } => {
            emit_server(
                app_handle,
                server,
                "kicked",
                serde_json::json!({"channel_id": channel_id, "reason": reason}),
            );
        }
        ServerMessage::ChannelUsers { channel_id, users } => {
            emit_server(
                app_handle,
                server,
                "channel-users",
                serde_json::json!({"channel_id": channel_id, "users": users}),
            );
        }
        ServerMessage::ChannelCounts { counts } => {
            emit_server(
                app_handle,
                server,
                "channel-counts",
                serde_json::json!({"counts": counts}),
            );
        }
        ServerMessage::LobbyPage {
            rows,
            next,
            total,
            sections,
            prefix,
        } => {
            emit_server(
                app_handle,
                server,
                "lobby-page",
                serde_json::json!({"rows": rows, "next": next, "total": total, "sections": sections, "prefix": prefix}),
            );
        }
        ServerMessage::WatchRefused {
            sharer_user_id,
            reason,
        } => {
            emit_server(
                app_handle,
                server,
                "watch-refused",
                serde_json::json!({"sharer_user_id": sharer_user_id, "reason": reason}),
            );
        }
        ServerMessage::AdminLoad { report } => {
            emit_server(app_handle, server, "admin-load", serde_json::json!(report));
        }
        ServerMessage::Users { rows, gone } => {
            emit_server(
                app_handle,
                server,
                "users",
                serde_json::json!({"rows": rows, "gone": gone}),
            );
        }
        ServerMessage::InviteReceived {
            channel_id,
            channel_name,
            invited_by,
        } => {
            emit_server(
                app_handle,
                server,
                "invite-received",
                serde_json::json!({"channel_id": channel_id, "channel_name": channel_name, "invited_by": invited_by}),
            );
        }
        ServerMessage::InviteAccepted {
            channel_id,
            user_id,
        } => {
            emit_server(
                app_handle,
                server,
                "invite-accepted",
                serde_json::json!({"channel_id": channel_id, "user_id": user_id}),
            );
        }
        ServerMessage::InviteDeclined {
            channel_id,
            user_id,
        } => {
            emit_server(
                app_handle,
                server,
                "invite-declined",
                serde_json::json!({"channel_id": channel_id, "user_id": user_id}),
            );
        }
        ServerMessage::PokeReceived {
            from_user_id,
            from_username,
            ciphertext,
            message_type,
            account: from_account,
        } => {
            // Decrypt the poke message using Signal Protocol
            let message = {
                let result = tokio::task::block_in_place(|| {
                    let mut sig = signal.lock().map_err(|e| format!("signal lock: {e}"))?;
                    let stores = sig
                        .stores
                        .as_mut()
                        .ok_or_else(|| "Signal not initialized".to_string())?;
                    tokio::runtime::Handle::current()
                        .block_on(voipc_crypto::session::decrypt_message(
                            stores,
                            from_user_id,
                            &ciphertext,
                            message_type,
                        ))
                        .map_err(|e| format!("decrypt poke: {e}"))
                });
                // Its sender's identity against the pins before it is shown (S-012)
                crate::account::check_seen(app_handle, server, account, signal, tcp_tx).await;
                match result {
                    Ok(plaintext) => {
                        // If PreKeySignalMessage, mark session as established
                        if message_type == 1 {
                            let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                            sig.session_up(from_user_id);
                        }
                        String::from_utf8_lossy(&plaintext).to_string()
                    }
                    Err(e) => {
                        tracing::warn!(from_user_id, "failed to decrypt poke: {e}");
                        String::new()
                    }
                }
            };

            emit_server(
                app_handle,
                server,
                "poke-received",
                serde_json::json!({
                    "from_user_id": from_user_id,
                    "from_username": from_username,
                    "from_account": from_account,
                    "message": message,
                }),
            );

            // Also inject the poke as a DM so it appears in chat history
            if !message.is_empty() {
                let timestamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                emit_server(
                    app_handle,
                    server,
                    "direct-chat-message",
                    serde_json::json!({
                        "from_user_id": from_user_id,
                        "from_username": from_username,
                        "from_account": from_account,
                        "to_user_id": own_user_id,
                        "content": format!("[Poke] {}", message),
                        "timestamp": timestamp,
                    }),
                );
            }

            // Flash/blink the window to get user attention (desktop only)
            #[cfg(not(target_os = "android"))]
            if let Some(window) = app_handle.get_webview_window("main") {
                let _ =
                    window.request_user_attention(Some(tauri::UserAttentionType::Informational));
            }
        }
        // ── Screenshare events ──
        ServerMessage::ScreenShareStarted {
            user_id,
            username,
            resolution,
        } => {
            emit_server(
                app_handle,
                server,
                "screenshare-started",
                serde_json::json!({"user_id": user_id, "username": username, "resolution": resolution}),
            );
        }
        ServerMessage::ScreenShareStopped { user_id } => {
            emit_server(
                app_handle,
                server,
                "screenshare-stopped",
                serde_json::json!({"user_id": user_id}),
            );
        }
        ServerMessage::WatchingScreenShare {
            sharer_user_id,
            codec,
        } => {
            // A watch starts over the session. When the relay puts us on an edge its
            // `WatchAt` follows at once, a watch of the same share again included (it
            // revoked the old ticket for a new one).
            let _ = edge_cmd.send(EdgeCmd::Close).await;
            // Before the first fragment arrives: the decode task builds its
            // decoder from this and rebuilds it when the value changes.
            watching_codec.store(codec as u8, Ordering::Relaxed);
            // A codec the WebView decodes goes to it from the first frame (view_queue.rs)
            let gen = crate::view_queue::watch(codec);
            emit_server(
                app_handle,
                server,
                "watching-screenshare",
                serde_json::json!({
                    "sharer_user_id": sharer_user_id,
                    "codec": format!("{codec:?}"),
                    "view": if gen.is_some() { "webview" } else { "native" },
                    "gen": gen.unwrap_or(0),
                }),
            );
        }
        ServerMessage::StoppedWatchingScreenShare { reason } => {
            let _ = edge_cmd.send(EdgeCmd::Close).await;
            crate::view_queue::native();
            emit_server(
                app_handle,
                server,
                "stopped-watching-screenshare",
                serde_json::json!({"reason": reason}),
            );
        }
        ServerMessage::ViewerCountChanged { viewer_count } => {
            share_viewers.store(viewer_count, Ordering::Relaxed);
            emit_server(
                app_handle,
                server,
                "viewer-count-changed",
                serde_json::json!({"viewer_count": viewer_count}),
            );
        }
        ServerMessage::KeyframeRequested => {
            // A viewer needs an IDR now: the capture loop reads the flag
            if let Some(c) = app_handle
                .state::<AppState>()
                .connections
                .read()
                .await
                .get(server)
            {
                c.keyframe_requested.store(true, Ordering::Relaxed);
            }
        }
        ServerMessage::ScreenShareError { reason } => {
            emit_server(
                app_handle,
                server,
                "screenshare-error",
                serde_json::json!({"reason": reason}),
            );
        }
        // ── E2E Encryption: PreKeyBundle → establish session + distribute sender keys ──
        ServerMessage::PreKeyBundle { user_id, bundle } => {
            // Their identity against the one first seen for their account.
            if let Some(link) = account {
                let a = link.session().check_identity(user_id, &bundle.identity_key);
                crate::account::run(app_handle, server, tcp_tx, a).await;
            }
            // Verify's, or what it was for has run out. Nothing to send means no session
            // (`live_bundle_wanted`)
            let wanted = !live || {
                let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                let now = voipc_crypto::time::now_millis();
                sig.pending_messages.iter().any(|m| m.fresh_for(user_id))
                    || sig.channels.live_bundle_wanted(
                        user_id,
                        channel_id_store.load(Ordering::Relaxed),
                        now,
                    )
            };
            if !wanted {
                signal
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .pending_sessions
                    .remove(&user_id);
                drain_pending_dms(user_id, signal, tcp_tx, (app_handle, server)).await;
                return;
            }
            handle_prekey_bundle(
                user_id,
                &bundle,
                own_user_id,
                signal,
                media_key,
                tcp_tx,
                channel_id_store,
                (app_handle, server),
            )
            .await;
        }
        ServerMessage::PreKeyBundleUnavailable { user_id } => {
            info!(
                user_id,
                "prekey bundle unavailable — cannot establish E2E session"
            );
            // Remove from pending so we don't loop
            let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
            sig.pending_sessions.remove(&user_id);
            sig.channels.live_no_bundle(user_id);
            // What waited for that session is going nowhere, and looks sent.
            // It need not mean they left: the request may be what was refused.
            let before = sig.pending_messages.len();
            sig.pending_messages.retain(|m| {
                !matches!(
                    m.target,
                    PendingTarget::Direct { target_user_id } | PendingTarget::Poke { target_user_id }
                        if target_user_id == user_id
                )
            });
            let expired = before - sig.pending_messages.len();
            drop(sig);
            if expired > 0 {
                let kept = account.is_some_and(|l| l.session().kept_for(user_id));
                emit_server(
                    app_handle,
                    server,
                    "dm-undelivered",
                    serde_json::json!({"user_id": user_id, "expired": expired, "kept": kept}),
                );
            }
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
            // About a hand-off: nobody wrote anything to anyone
            let sealed = signal
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .channels
                .live_undelivered_was_sealed(target_user_id, voipc_crypto::time::now_millis());
            if sealed {
                return;
            }
            // Between two accounts with cloud copies on, it went into the stored
            // log as well (send_direct_message): they read it when they are back.
            let kept = account.is_some_and(|l| l.session().kept_for(target_user_id));
            emit_server(
                app_handle,
                server,
                "dm-undelivered",
                serde_json::json!({"user_id": target_user_id, "kept": kept}),
            );
        }
        ServerMessage::IdentityKeyChanged {
            user_id,
            new_identity_key,
        } => {
            emit_server(
                app_handle,
                server,
                "identity-key-changed",
                serde_json::json!({"user_id": user_id, "new_identity_key": new_identity_key}),
            );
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
        } => {
            handle_encrypted_direct_message(
                from_user_id,
                &from_username,
                from_account,
                to_user_id,
                &ciphertext,
                message_type,
                timestamp,
                own_user_id,
                signal,
                app_handle,
                server,
                (account, tcp_tx),
            );
        }
        // ── E2E: Encrypted channel message → decrypt and emit as plaintext ──
        ServerMessage::EncryptedChannelChatMessage {
            channel_id,
            user_id,
            username,
            ciphertext,
            timestamp,
        } => {
            handle_encrypted_channel_message(
                channel_id,
                user_id,
                &username,
                &ciphertext,
                timestamp,
                own_user_id,
                channel_id_store.load(Ordering::Relaxed),
                signal,
                app_handle,
                server,
            );
        }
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
            handle_sender_key_received(
                channel_id,
                from_user_id,
                &distribution_message,
                message_type,
                own_user_id,
                channel_id_store.load(Ordering::Relaxed),
                signal,
                media_key,
                tcp_tx,
                (app_handle, server),
            )
            .await;
        }
        ServerMessage::MediaKeyReceived {
            channel_id,
            from_user_id,
            encrypted_media_key,
            message_type,
        } => {
            handle_media_key_received(
                channel_id,
                from_user_id,
                &encrypted_media_key,
                message_type,
                signal,
                media_key,
                channel_id_store,
                app_handle,
                server,
            )
            .await;
        }
        // ── Moderation ──
        ServerMessage::AdminStatus { user_id, is_admin } => {
            // `own` decided here: a role admin's comes right after the
            // sign-in, before the page may know its own id on this server
            emit_server(
                app_handle,
                server,
                "admin-status",
                serde_json::json!({"user_id": user_id, "is_admin": is_admin, "own": user_id == own_user_id}),
            );
        }
        ServerMessage::AdminError { reason } => {
            emit_server(
                app_handle,
                server,
                "admin-error",
                serde_json::json!({"reason": reason}),
            );
        }
        ServerMessage::AdminBans { bans } => {
            emit_server(
                app_handle,
                server,
                "admin-bans",
                serde_json::json!({"bans": bans}),
            );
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
        ServerMessage::AdminBansPaged {
            search,
            offset,
            total,
            bans,
        } => {
            emit_server(
                app_handle,
                server,
                "admin-bans-page",
                serde_json::json!({"search": search, "offset": offset, "total": total, "bans": bans}),
            );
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
        // ── Channel history hand-off ──
        ServerMessage::ChannelHistoryRequested {
            channel_id,
            from_user_id,
        } => {
            emit_server(
                app_handle,
                server,
                "channel-history-requested",
                serde_json::json!({"channel_id": channel_id, "from_user_id": from_user_id}),
            );
        }
        ServerMessage::ChannelHistoryReceived {
            channel_id,
            from_user_id,
            from_username,
            ciphertext,
            message_type,
        } => {
            handle_channel_history_received(
                channel_id,
                from_user_id,
                &from_username,
                &ciphertext,
                message_type,
                channel_id_store.load(Ordering::Relaxed),
                signal,
                app_handle,
                server,
                (account, tcp_tx),
            );
        }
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
        } => {
            // Only for the share we watch: an edge is dialled for nothing else
            if watching_user_id_shared.load(Ordering::Relaxed) != sharer_user_id {
                debug!(sharer_user_id, "WatchAt for a share not watched, ignoring");
            } else {
                let cmd = match edge {
                    Some(view) => EdgeCmd::Open {
                        sharer: sharer_user_id,
                        placement,
                        view,
                    },
                    None => EdgeCmd::Close,
                };
                let _ = edge_cmd.send(cmd).await;
            }
        }
        ServerMessage::VideoLossSummary { reporters, viewers } => {
            // In place of each viewer's report past 8 viewers: the same majority, counted
            // by the relay
            if loss_summary_steps_down(reporters, viewers, share_loss_ms, screenshare::epoch_ms()) {
                info!(reporters, viewers, "most viewers report frame loss");
            }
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
async fn run_live_frame(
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
async fn live_task(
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

/// What `account::check_seen` needs, for a handler that shows what it decrypts.
type SeenCheck<'a> = (Option<&'a crate::account::AccountLink>, &'a ControlTx);

/// The identity a decrypt just took in (a session the peer opened, which no
/// bundle check sees) against the pins now, before what it decrypted is
/// shown: a changed key is warned of no later than its first message (S-012).
/// The message loop checks again after every message, for the rest.
fn check_seen_now(
    app_handle: &tauri::AppHandle,
    server: &str,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    (account, tcp_tx): SeenCheck<'_>,
) {
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(crate::account::check_seen(
            app_handle, server, account, signal, tcp_tx,
        ))
    });
}

/// Decrypt a member's channel-history blob (JSON `{ v, messages }`) and hand
/// the messages to the UI, which validates and merges them.
#[allow(clippy::too_many_arguments)]
fn handle_channel_history_received(
    channel_id: u32,
    from_user_id: u32,
    from_username: &str,
    ciphertext: &[u8],
    message_type: u8,
    own_channel_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    app_handle: &tauri::AppHandle,
    server: &str,
    seen: SeenCheck<'_>,
) {
    // A conversation arriving from somebody the roster does not put in that
    // channel with us is not history, it is an injection: we file it, show it
    // and hand it on to the next newcomer as `shared`. The two other pairwise
    // paths ask the same question.
    {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        // On the live path no roster says who is in a text channel: there it has to be
        // somebody we asked, lately.
        let welcome = if seen.1.proto() >= LIVE_PATH_SINCE && sig.channels.is_text(channel_id) {
            let now = voipc_crypto::time::now_millis();
            sig.channels
                .live_answer_wanted(channel_id, from_user_id, now)
        } else {
            sig.channels
                .shares_channel_with(own_channel_id, channel_id, from_user_id)
        };
        if !welcome {
            debug!(
                from_user_id,
                channel_id, "history from a non-member, dropped"
            );
            return;
        }
    }

    let result = tokio::task::block_in_place(|| {
        let mut sig = signal.lock().map_err(|e| format!("signal lock: {e}"))?;
        let stores = sig
            .stores
            .as_mut()
            .ok_or_else(|| "Signal not initialized".to_string())?;
        tokio::runtime::Handle::current()
            .block_on(voipc_crypto::session::decrypt_message(
                stores,
                from_user_id,
                ciphertext,
                message_type,
            ))
            .map_err(|e| format!("decrypt history: {e}"))
    });
    check_seen_now(app_handle, server, signal, seen);
    let plaintext = match result {
        Ok(p) => p,
        Err(e) => {
            warn!(from_user_id, channel_id, "channel history rejected: {}", e);
            return;
        }
    };
    if message_type == 1 {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        sig.session_up(from_user_id);
    }
    let messages = match voipc_crypto::open_history_payload(channel_id, &plaintext) {
        Ok(list) => list,
        Err(e) => {
            warn!(from_user_id, channel_id, "channel history rejected: {}", e);
            return;
        }
    };
    emit_server(
        app_handle,
        server,
        "channel-history-received",
        serde_json::json!({
            "channel_id": channel_id,
            "from_user_id": from_user_id,
            "from_username": from_username,
            "messages": messages,
        }),
    );
}

// ── E2E Helper functions ─────────────────────────────────────────────────

/// Whether someone listed in `channel` is asked for a bundle now. On the live path sessions
/// open when there is something to say, and a list of General costs nothing: only a room
/// we stand in has a key dance to do.
fn asks_bundles(live: bool, channel: u32, own_room: u32) -> bool {
    !live || (channel == own_room && own_room != 0)
}

/// Asks the bundles of `users`, listed in `channel` (`text`: a text channel), that
/// `asks_bundles` says, except in a voice room under the group key: its keys come from its
/// epoch key, one welcome in all (spec §5.9), and no key goes over a session there
/// (`group_key_on`). The N asks and N session set-ups a join cost on the old path would only
/// queue ahead of the keyholder's frames, which have deadlines. DMs and pokes open their
/// sessions when there is something to say, and the room's history hand-off opens its few
/// with the ask (`ask_history`). The browser's `roomAsksBundles`.
async fn ask_listed_bundles(
    channel: u32,
    text: bool,
    own_room: u32,
    users: &[UserInfo],
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: &ControlTx,
) {
    let live = tcp_tx.proto() >= LIVE_PATH_SINCE;
    if asks_bundles(live, channel, own_room) && (text || !group_key_on(signal)) {
        request_prekey_bundles_for_users(users, own_user_id, signal, tcp_tx).await;
    }
}

/// Whether a history ask for a channel goes sealed, as a direct message (plan 2k: the
/// history hand-off, DM path), where the new-member wait lets it: on the live path, in a text
/// channel, and in a voice room under the group key (`gk_on`), where no sender key comes for
/// the old ask to wait on and no bundle was asked at the join. Elsewhere plain frames ask.
/// The browser's `historyAskSealed`.
fn history_goes_sealed(live: bool, text: bool, gk_on: bool) -> bool {
    live && (text || gk_on)
}

/// Asks a few of `targets` for `channel_id`'s recent chat (`text`: a text channel). Who was
/// asked; none: nobody there can share it yet. Sealed where it can be (`history_goes_sealed`):
/// the relay sees "R wrote to S", not for which channel, and it goes when a session both ends
/// hold is up, opened for it if need be (`live_ask_history`, then the live task). Under the
/// new-member wait a direct message is refused, so there, as on the old path, plain frames ask
/// whoever already has a session. A pairwise session is all an answer needs: history travels
/// over that, not over the channel's group key, and asking for the group key here would block
/// the one repair a member has when keying went wrong. The manual resync
/// (`request_channel_history`) and a group-key voice room's entry (`ask_room_history`) both
/// ask here.
pub(crate) async fn ask_history(
    signal: &std::sync::Mutex<SignalState>,
    tcp_tx: &ControlTx,
    channel_id: u32,
    targets: &[u32],
    text: bool,
) -> Result<Vec<u32>, String> {
    let live = tcp_tx.proto() >= LIVE_PATH_SINCE;
    let now = voipc_crypto::time::now_millis();
    let plain: Vec<u32> = {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        if history_goes_sealed(live, text, sig.gk.on()) && !sig.direct_held {
            let asked = sig.channels.live_ask_history(channel_id, targets, now);
            if !asked.is_empty() {
                sig.live_wake.notify_one();
            }
            return Ok(asked);
        }
        let reachable: Vec<u32> = targets
            .iter()
            .copied()
            .filter(|uid| sig.established_sessions.contains(uid))
            .collect();
        let picked: Vec<u32> = voipc_crypto::pick_history_sources(&reachable)
            .into_iter()
            .collect();
        // No roster says who is in a text channel on the live path: its answer is taken only
        // from who was asked
        if live && text {
            for target in &picked {
                sig.channels.live_note_asked(channel_id, *target, now);
            }
        }
        picked
    };
    for target_user_id in &plain {
        send_tcp_message(
            tcp_tx,
            &ClientMessage::RequestChannelHistory {
                channel_id,
                target_user_id: *target_user_id,
            },
        )
        .await?;
    }
    Ok(plain)
}

/// The history ask of a voice room just entered, `sources` the sharers we mean to ask (none
/// in an anonymous room). The old path asks each one once its sender key arrives
/// (`take_history_wanted`). Under the group key none arrives, so the ask goes now, sealed
/// (`ask_history`), as the browser's does. Never in channel 0, as before.
async fn ask_room_history(
    signal: &std::sync::Mutex<SignalState>,
    tcp_tx: &ControlTx,
    channel_id: u32,
    sources: HashSet<u32>,
) {
    let targets: Vec<u32> = {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        if channel_id == 0 || !sig.gk.on() {
            sig.channels.want_history_from(channel_id, sources);
            return;
        }
        sources.into_iter().collect()
    };
    match ask_history(signal, tcp_tx, channel_id, &targets, false).await {
        Ok(asked) => debug!(channel_id, ?asked, "asked for the room's recent chat"),
        Err(e) => debug!(channel_id, "could not ask for the room's recent chat: {e}"),
    }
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

/// Request prekey bundles for users we don't yet have sessions with.
async fn request_prekey_bundles_for_users(
    users: &[UserInfo],
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: &ControlTx,
) {
    let mut to_request = Vec::new();

    {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        if !sig.initialized {
            return;
        }
        for user in users {
            // Nobody: a join or leave the server would not name, because the
            // channel hides who is in it. It is a count, not a person.
            if user.user_id == 0 || user.user_id == own_user_id {
                continue;
            }
            if sig.established_sessions.contains(&user.user_id) {
                continue;
            }
            if sig.pending_sessions.contains(&user.user_id) {
                continue;
            }
            sig.pending_sessions.insert(user.user_id);
            to_request.push(user.user_id);
        }
    }

    for uid in to_request {
        info!(
            target_user_id = uid,
            "requesting prekey bundle for E2E session"
        );
        let msg = ClientMessage::RequestPreKeyBundle {
            target_user_id: uid,
        };
        if let Err(e) = send_tcp_message(tcp_tx, &msg).await {
            warn!(uid, "failed to request prekey bundle: {}", e);
        }
    }
}

/// Handle a PreKeyBundle response: establish pairwise session, then distribute
/// our sender key for the current channel.
#[allow(clippy::too_many_arguments)]
async fn handle_prekey_bundle(
    remote_user_id: u32,
    bundle: &PreKeyBundleData,
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    tcp_tx: &ControlTx,
    channel_id_store: &Arc<AtomicU32>,
    ui: (&tauri::AppHandle, &str),
) {
    // Establish the pairwise session using block_in_place for !Send futures
    let session_result = tokio::task::block_in_place(|| {
        let mut sig = signal.lock().map_err(|e| format!("signal lock: {e}"))?;
        let stores = sig
            .stores
            .as_mut()
            .ok_or_else(|| "Signal not initialized".to_string())?;

        tokio::runtime::Handle::current()
            .block_on(voipc_crypto::session::establish_session(
                stores,
                remote_user_id,
                bundle,
            ))
            .map_err(|e| format!("establish_session failed: {e}"))
    });

    match session_result {
        Ok(()) => {
            info!(remote_user_id, "E2E session established");
            {
                let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                sig.session_up(remote_user_id);
            }

            // Drain any pending direct messages for this user
            drain_pending_dms(remote_user_id, signal, tcp_tx, ui).await;

            // Distribute our sender key (and the channel media key) for the
            // channel we stand in and for every text channel we are in — the
            // server drops a distribution for a channel either of us is not in.
            // On the live path, the room alone: a text channel's key goes to who a check
            // named, and a session opening names nobody.
            let channels = {
                let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                sig.channels.keyed_by_a_bundle(
                    channel_id_store.load(Ordering::Relaxed),
                    tcp_tx.proto() >= LIVE_PATH_SINCE,
                )
            };
            for channel in channels {
                if channel == 0 {
                    continue;
                }
                distribute_sender_key_to_user(
                    channel,
                    remote_user_id,
                    own_user_id,
                    signal,
                    media_key,
                    tcp_tx,
                )
                .await;
            }
        }
        Err(e) => {
            warn!(remote_user_id, "failed to establish E2E session: {}", e);
            let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
            sig.pending_sessions.remove(&remote_user_id);
        }
    }
}

/// Create our sender key distribution message for a channel, encrypt it pairwise,
/// and send it to a specific user. On success also hands them the channel's
/// media key (if we hold one) over the same pairwise session. Never under the
/// group key (`group_key_on`).
async fn distribute_sender_key_to_user(
    channel_id: u32,
    target_user_id: u32,
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    tcp_tx: &ControlTx,
) {
    if group_key_on(signal) {
        return;
    }
    if send_sender_key(channel_id, target_user_id, own_user_id, signal, tcp_tx).await {
        distribute_media_key_to_user(channel_id, target_user_id, signal, media_key, tcp_tx).await;
    }
}

/// Rotate our own sender key for a channel somebody has left, and hand the new
/// one to the members still there.
///
/// Called before sending, so an idle member never pays for it: the cost is one
/// key per remaining member, and only for whoever actually writes next.
pub async fn rotate_sender_key_if_stale(
    channel_id: u32,
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: &ControlTx,
) {
    let targets: Vec<u32> = {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        let SignalState {
            stores, channels, ..
        } = &mut *sig;
        channels.take_rotation_targets(stores.as_mut(), own_user_id, channel_id)
    };
    if targets.is_empty() {
        return;
    }
    info!(
        channel_id,
        members = targets.len(),
        "rotating sender key after a member left"
    );
    for target_user_id in targets {
        send_sender_key(channel_id, target_user_id, own_user_id, signal, tcp_tx).await;
    }
}

/// Hand our sender key for `channel_id` to one member. Returns whether it went.
async fn send_sender_key(
    channel_id: u32,
    target_user_id: u32,
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: &ControlTx,
) -> bool {
    // The server relays a distribution only between two members of the channel
    // it names, and drops the rest without a word. Recording one of those as
    // distributed is what makes reciprocation skip a member who never received
    // anything — so membership is checked here, once, for every caller.
    {
        let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        if !sig.channels.is_member(channel_id, target_user_id) {
            debug!(
                target_user_id,
                channel_id, "not a member, sender key not sent"
            );
            return false;
        }
    }

    let result = tokio::task::block_in_place(|| {
        let mut sig = signal.lock().map_err(|e| format!("signal lock: {e}"))?;
        let stores = sig
            .stores
            .as_mut()
            .ok_or_else(|| "Signal not initialized".to_string())?;
        let handle = tokio::runtime::Handle::current();

        // Create the sender key distribution message
        let dist_msg = handle
            .block_on(voipc_crypto::group::create_distribution_message(
                stores,
                own_user_id,
                channel_id,
            ))
            .map_err(|e| format!("create_distribution_message: {e}"))?;

        // Encrypt it pairwise for the target user
        let (ciphertext, msg_type) = handle
            .block_on(voipc_crypto::session::encrypt_message(
                stores,
                target_user_id,
                &dist_msg,
            ))
            .map_err(|e| format!("encrypt sender key: {e}"))?;

        Ok::<_, String>((ciphertext, msg_type))
    });

    match result {
        Ok((ciphertext, msg_type)) => {
            let msg = ClientMessage::DistributeSenderKey {
                channel_id,
                target_user_id,
                distribution_message: ciphertext,
                message_type: msg_type,
            };
            if let Err(e) = send_tcp_message(tcp_tx, &msg).await {
                warn!(target_user_id, "failed to send sender key: {}", e);
                false
            } else {
                info!(target_user_id, channel_id, "sender key distributed");
                let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                sig.channels.record_distributed(channel_id, target_user_id);
                true
            }
        }
        Err(e) => {
            warn!(
                target_user_id,
                channel_id, "failed to distribute sender key: {}", e
            );
            false
        }
    }
}

/// Mint the channel's next media key and hand it to whoever is left, if we are
/// the one elected to.
///
/// A member who walks out keeps the AES-256-GCM key of the room they were in,
/// and the relay could go on forwarding them packets — or somebody could have
/// been recording the traffic and be handed the key later. So the key does not
/// outlive the membership it was given for.
///
/// Nobody is asked who should do it: every member elects the lowest remaining
/// user id from the roster they hold. Two members whose rosters disagree for a
/// moment both mint, and `MediaKeyRing::install` settles it the same way on
/// every client. The generation before this one stays usable for a moment so a
/// packet already in flight is not a gap in the audio.
async fn rotate_media_key_if_minter(
    channel_id: u32,
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    tcp_tx: &ControlTx,
    app_handle: &tauri::AppHandle,
    server: &str,
) {
    let remaining: Vec<u32> = {
        let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        // Under the group key the leave's opening commit re-keys the room
        if sig.channels.media_key_minter(channel_id) != Some(own_user_id) || sig.gk.on() {
            return;
        }
        sig.channels.others_in(channel_id, own_user_id)
    };

    // The one after ours, or the channel's first where we hold none — the
    // member who held it has left and nobody else is going to send one. The
    // rule lives in `MediaKeyRing` because the browser needs the same answer.
    let next_id = {
        let guard = media_key.lock().unwrap_or_else(PoisonError::into_inner);
        guard.next_generation(channel_id)
    };

    match MediaKey::generate(channel_id, next_id, own_user_id) {
        Ok(key) => install_media_key(media_key, channel_id, key, app_handle, server),
        Err(e) => {
            error!(channel_id, "media key rotation failed: {}", e);
            return;
        }
    }
    info!(
        channel_id,
        key_id = next_id,
        members = remaining.len(),
        "rotated media key after a member left"
    );
    for target in remaining {
        distribute_media_key_to_user(channel_id, target, signal, media_key, tcp_tx).await;
    }
}

/// Store a media key for voice/video and tell the UI (clears any
/// "waiting for media key" warning).
///
/// `own_channel` is the room we are standing in: the ring refuses a key for
/// anywhere else, because the channel named inside a key is its sender's claim
/// and `has_channel` gates every media path there is.
fn install_media_key(
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    own_channel: u32,
    key: MediaKey,
    app_handle: &tauri::AppHandle,
    server: &str,
) {
    let (channel_id, key_id) = (key.channel_id, key.key_id);
    let installed = {
        let mut guard = media_key.lock().unwrap_or_else(PoisonError::into_inner);
        guard.install(key, own_channel)
    };
    if !installed {
        return;
    }
    emit_server(
        app_handle,
        server,
        "media-key-installed",
        serde_json::json!({"channel_id": channel_id, "key_id": key_id}),
    );
}

/// Encrypt our current media key for `channel_id` with the pairwise session
/// to `target_user_id` and send it. Silently does nothing if we hold no key
/// for that channel (then we are waiting for one ourselves).
async fn distribute_media_key_to_user(
    channel_id: u32,
    target_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    tcp_tx: &ControlTx,
) {
    let key_bytes = {
        let guard = media_key.lock().unwrap_or_else(PoisonError::into_inner);
        match guard.current() {
            Some(k) if k.channel_id == channel_id => k.to_bytes(),
            _ => return,
        }
    };

    let result = encrypt_pairwise(signal, target_user_id, &key_bytes)
        .map_err(|e| format!("encrypt media key: {e}"));

    match result {
        Ok((encrypted_media_key, message_type)) => {
            let msg = ClientMessage::DistributeMediaKey {
                channel_id,
                target_user_id,
                encrypted_media_key,
                message_type,
            };
            match send_tcp_message(tcp_tx, &msg).await {
                Ok(()) => info!(target_user_id, channel_id, "media key distributed"),
                Err(e) => warn!(target_user_id, "failed to send media key: {}", e),
            }
        }
        Err(e) => warn!(
            target_user_id,
            channel_id, "failed to distribute media key: {}", e
        ),
    }
}

/// Decrypt a media key sent by a channel member and install it if it is for
/// our current channel and not older than what we already hold.
#[allow(clippy::too_many_arguments)]
async fn handle_media_key_received(
    channel_id: u32,
    from_user_id: u32,
    ciphertext: &[u8],
    message_type: u8,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    channel_id_store: &Arc<AtomicU32>,
    app_handle: &tauri::AppHandle,
    server: &str,
) {
    let current = channel_id_store.load(Ordering::Relaxed);
    // The same check the sender key makes, and for a bigger prize: this is the
    // key our microphone encrypts under. The server relays a media key only
    // between two members of the channel it names — but the server is the
    // adversary here, so without this anybody who can get a pairwise session
    // with us (which is anybody on the server) hands us the key we then speak
    // under, and the relay forwards our packets to them.
    {
        let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        if !sig
            .channels
            .shares_channel_with(current, channel_id, from_user_id)
        {
            debug!(
                from_user_id,
                channel_id, "media key from a non-member, dropped"
            );
            return;
        }
    }

    let result = tokio::task::block_in_place(|| {
        let mut sig = signal.lock().map_err(|e| format!("signal lock: {e}"))?;
        let stores = sig
            .stores
            .as_mut()
            .ok_or_else(|| "Signal not initialized".to_string())?;
        let plaintext = tokio::runtime::Handle::current()
            .block_on(voipc_crypto::session::decrypt_message(
                stores,
                from_user_id,
                ciphertext,
                message_type,
            ))
            .map_err(|e| format!("decrypt media key: {e}"))?;
        MediaKey::from_bytes(&plaintext).map_err(|e| format!("parse media key: {e}"))
    });

    let key = match result {
        Ok(k) => k,
        Err(e) => {
            warn!(from_user_id, channel_id, "media key rejected: {}", e);
            return;
        }
    };

    // A PreKeySignalMessage establishes the session on our side as well
    if message_type == 1 {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        sig.session_up(from_user_id);
    }

    if key.channel_id != channel_id || channel_id != current {
        info!(
            from_user_id,
            channel_id, current, "ignoring media key for another channel"
        );
        return;
    }
    // `install` decides: a later generation wins, and within one generation
    // the lower minter does, so two members who disagreed about the roster for
    // a moment converge on the same key instead of going deaf to each other.
    let key_id = key.key_id;
    install_media_key(media_key, current, key, app_handle, server);
    info!(from_user_id, channel_id, key_id, "media key offered");
}

/// Handle a received sender key: decrypt pairwise, process distribution message,
/// and reciprocate by sending our own sender key if needed.
#[allow(clippy::too_many_arguments)]
async fn handle_sender_key_received(
    channel_id: u32,
    from_user_id: u32,
    ciphertext: &[u8],
    message_type: u8,
    own_user_id: u32,
    own_channel_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    tcp_tx: &ControlTx,
    ui: (&tauri::AppHandle, &str),
) {
    // The mirror of the check `send_sender_key` makes outbound. The server
    // relays a distribution only between two members — but the server is the
    // adversary here, and without this a stranger with a colluding relay
    // installs a key for a channel they were never in and then writes to it.
    {
        let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        if !sig
            .channels
            .shares_channel_with(own_channel_id, channel_id, from_user_id)
        {
            debug!(
                from_user_id,
                channel_id, "sender key from a non-member, dropped"
            );
            return;
        }
    }

    let result = tokio::task::block_in_place(|| {
        let mut sig = signal.lock().map_err(|e| format!("signal lock: {e}"))?;
        let stores = sig
            .stores
            .as_mut()
            .ok_or_else(|| "Signal not initialized".to_string())?;
        let handle = tokio::runtime::Handle::current();

        // Decrypt the pairwise-encrypted sender key blob
        let plaintext = handle
            .block_on(voipc_crypto::session::decrypt_message(
                stores,
                from_user_id,
                ciphertext,
                message_type,
            ))
            .map_err(|e| format!("decrypt sender key: {e}"))?;

        // Process the sender key distribution message
        handle
            .block_on(voipc_crypto::group::process_distribution_message(
                stores,
                from_user_id,
                channel_id,
                &plaintext,
            ))
            .map_err(|e| format!("process distribution message: {e}"))?;

        Ok::<_, String>(())
    });

    match result {
        Ok(()) => {
            info!(
                from_user_id,
                channel_id, "sender key received and processed"
            );

            // If PreKeySignalMessage, session was auto-established on our side
            if message_type == 1 {
                let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                sig.session_up(from_user_id);
            }

            // Track the received sender key
            {
                let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                sig.channels.record_received(channel_id, from_user_id);
            }

            // Reciprocate: send our sender key if we haven't already
            let need_reciprocate = {
                let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                !sig.channels.has_distributed(channel_id, from_user_id)
            };

            if need_reciprocate {
                distribute_sender_key_to_user(
                    channel_id,
                    from_user_id,
                    own_user_id,
                    signal,
                    media_key,
                    tcp_tx,
                )
                .await;
            }

            // Drain any pending channel messages now that we have sender keys
            drain_pending_channel_messages(channel_id, own_user_id, signal, tcp_tx, ui).await;

            // A member whose sender key arrives holds a pairwise session with
            // us (they just used it), so this is the moment to ask them for
            // recent chat — once each, for as many sharers as we lined up.
            let ask = {
                let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                let asked = sig.channels.take_history_wanted(channel_id, from_user_id);
                channel_id != 0 && asked
            };
            if ask {
                let _ = send_tcp_message(
                    tcp_tx,
                    &ClientMessage::RequestChannelHistory {
                        channel_id,
                        target_user_id: from_user_id,
                    },
                )
                .await;
            }
        }
        Err(e) => {
            warn!(
                from_user_id,
                channel_id, "failed to process sender key: {}", e
            );
        }
    }
}

/// Drain and send pending direct messages for a specific user whose session was just established.
/// Any queued direct message whose session exists now goes out. A session comes
/// up with our own bundle request, or with whatever the peer sends first: a
/// sender key or a poke opens it as well as a message does.
async fn drain_ready_dms(
    signal: &Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: &ControlTx,
    ui: (&tauri::AppHandle, &str),
) {
    let ready: Vec<u32> = {
        let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        let mut ids: Vec<u32> = sig
            .pending_messages
            .iter()
            .filter_map(|m| match m.target {
                PendingTarget::Direct { target_user_id }
                | PendingTarget::Poke { target_user_id }
                    if sig.established_sessions.contains(&target_user_id) =>
                {
                    Some(target_user_id)
                }
                _ => None,
            })
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    };
    for id in ready {
        drain_pending_dms(id, signal, tcp_tx, ui).await;
    }
}

async fn drain_pending_dms(
    target_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: &ControlTx,
    (app_handle, server): (&tauri::AppHandle, &str),
) {
    // Extract pending DMs for this target, each with the id it was shown under
    // and the destruction timer it was written under
    let mut pokes = Vec::new();
    let pending: Vec<(String, String, Option<u32>, crate::crypto::Extras)> = {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        let mut remaining = Vec::new();
        let mut to_send = Vec::new();
        let mut expired = 0u32;
        for msg in sig.pending_messages.drain(..) {
            match &msg.target {
                PendingTarget::Direct {
                    target_user_id: tid,
                } if *tid == target_user_id => {
                    // Only send if queued less than 60 seconds ago
                    if msg.queued_at.elapsed().as_secs() < 60 {
                        to_send.push((msg.id, msg.content, msg.ttl_secs, msg.extras));
                    } else {
                        expired += 1;
                    }
                }
                PendingTarget::Poke {
                    target_user_id: tid,
                } if *tid == target_user_id => {
                    if msg.queued_at.elapsed().as_secs() < 60 {
                        pokes.push(msg.content);
                    } else {
                        expired += 1;
                    }
                }
                _ => remaining.push(msg),
            }
        }
        if expired > 0 {
            warn!(target_user_id, expired, "dropped expired pending DMs");
            // Shown as sent when it was typed; say that it was not (H4-10)
            emit_server(
                app_handle,
                server,
                "dm-undelivered",
                serde_json::json!({"user_id": target_user_id, "expired": expired}),
            );
        }
        sig.pending_messages = remaining;
        to_send
    };

    for message in pokes {
        match encrypt_pairwise(signal, target_user_id, message.as_bytes()) {
            Ok((ciphertext, message_type)) => {
                let _ = send_tcp_message(
                    tcp_tx,
                    &ClientMessage::SendPoke {
                        target_user_id,
                        ciphertext,
                        message_type,
                    },
                )
                .await;
            }
            Err(e) => warn!(target_user_id, "failed to encrypt a queued poke: {}", e),
        }
    }

    for (id, content, ttl_secs, extras) in pending {
        let payload = crate::crypto::envelope_with(&id, &content, ttl_secs, &extras);
        let result =
            encrypt_pairwise(signal, target_user_id, &payload).map_err(|e| format!("encrypt: {e}"));

        match result {
            Ok((ciphertext, message_type)) => {
                let msg = ClientMessage::SendEncryptedDirectMessage {
                    target_user_id,
                    ciphertext,
                    message_type,
                };
                if let Err(e) = send_tcp_message(tcp_tx, &msg).await {
                    warn!(target_user_id, "failed to send queued DM: {}", e);
                } else {
                    info!(target_user_id, "sent queued DM");
                }
            }
            Err(e) => {
                warn!(target_user_id, "failed to encrypt queued DM: {}", e);
            }
        }
    }
}

/// Drain and send pending channel messages for a channel whose sender keys are now ready.
async fn drain_pending_channel_messages(
    channel_id: u32,
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: &ControlTx,
    (app_handle, server): (&tauri::AppHandle, &str),
) {
    // Extract pending channel messages, each with the id it was shown under and
    // the destruction timer it was written under
    let pending: Vec<(String, String, Option<u32>, crate::crypto::Extras)> = {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        let mut remaining = Vec::new();
        let mut to_send = Vec::new();
        let mut expired = 0u32;
        for msg in sig.pending_messages.drain(..) {
            match &msg.target {
                PendingTarget::Channel { channel_id: cid } if *cid == channel_id => {
                    if msg.queued_at.elapsed().as_secs() < 60 {
                        to_send.push((msg.id, msg.content, msg.ttl_secs, msg.extras));
                    } else {
                        expired += 1;
                    }
                }
                _ => remaining.push(msg),
            }
        }
        if expired > 0 {
            warn!(
                channel_id,
                expired, "dropped expired pending channel messages"
            );
            emit_server(
                app_handle,
                server,
                "channel-undelivered",
                serde_json::json!({"channel_id": channel_id, "expired": expired}),
            );
        }
        sig.pending_messages = remaining;
        to_send
    };

    if pending.is_empty() {
        return;
    }
    // These were written before we had anybody to send them to, and somebody
    // may have left the channel in between — in which case our chain is stale
    // and the leaver can still read along it. Sending is the moment that costs
    // a rotation, and this is a send; `send_channel_message` does the same
    // thing for a message typed now.
    rotate_sender_key_if_stale(channel_id, own_user_id, signal, tcp_tx).await;

    for (id, content, ttl_secs, extras) in pending {
        let payload = crate::crypto::envelope_with(&id, &content, ttl_secs, &extras);
        let result = encrypt_group(signal, own_user_id, channel_id, &payload)
            .map_err(|e| format!("group encrypt: {e}"));

        match result {
            // Past what the relay takes: it would refuse it naming no message, so its row,
            // shown as pending, is marked not sent here (the browser's `sendChannelCiphertext`)
            Ok(ciphertext)
                if ciphertext.len() > voipc_crypto::group_state::EarlyPost::MAX_SEALED =>
            {
                warn!(channel_id, "queued channel msg too large, not sent");
                let said = crate::gk_net::not_sent_said(channel_id, Some(id));
                emit_server(app_handle, server, "channel-not-sent", said);
            }
            Ok(ciphertext) => {
                let msg = ClientMessage::SendEncryptedChannelMessage {
                    channel_id,
                    ciphertext,
                };
                if let Err(e) = send_tcp_message(tcp_tx, &msg).await {
                    warn!(channel_id, "failed to send queued channel msg: {}", e);
                } else {
                    info!(channel_id, "sent queued channel message");
                }
            }
            Err(e) => {
                warn!(channel_id, "failed to encrypt queued channel msg: {}", e);
            }
        }
    }
}

/// Decrypt an encrypted direct message and emit it as a plaintext event to the frontend.
/// Note: Server echoes encrypted DMs back to the sender, but the sender cannot decrypt
/// their own ciphertext (ratchet has advanced). We skip those — the sender emits locally.
#[allow(clippy::too_many_arguments)]
fn handle_encrypted_direct_message(
    from_user_id: u32,
    from_username: &str,
    from_account: Option<[u8; 16]>,
    to_user_id: u32,
    ciphertext: &[u8],
    message_type: u8,
    timestamp: u64,
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    app_handle: &tauri::AppHandle,
    server: &str,
    seen: SeenCheck<'_>,
) {
    // Skip our own echoed messages — the sender emits locally in commands.rs.
    // Attempting to decrypt would corrupt the Signal ratchet state.
    if from_user_id == own_user_id {
        return;
    }

    let result = tokio::task::block_in_place(|| {
        let mut sig = signal.lock().map_err(|e| format!("signal lock: {e}"))?;
        let stores = sig
            .stores
            .as_mut()
            .ok_or_else(|| "Signal not initialized".to_string())?;

        tokio::runtime::Handle::current()
            .block_on(voipc_crypto::session::decrypt_message(
                stores,
                from_user_id,
                ciphertext,
                message_type,
            ))
            .map_err(|e| format!("decrypt DM: {e}"))
    });
    check_seen_now(app_handle, server, signal, seen);

    match result {
        Ok(plaintext) => {
            // If this was a PreKeySignalMessage, mark session as established
            if message_type == 1 {
                let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                sig.session_up(from_user_id);
            }
            // A history hand-off, before anything could show it: no line, no toast, no
            // copy, and no window flashing at the person who was only asked.
            if let Some(sealed) = voipc_crypto::open_sealed(&plaintext) {
                route_sealed(
                    sealed,
                    from_user_id,
                    from_username,
                    signal,
                    app_handle,
                    server,
                );
                return;
            }

            if let Some(link) = seen.0 {
                link.session().note_direct(from_user_id);
            }

            // A DM carries the same envelope a channel message does since
            // 0.9.0; anything else reads as the text itself.
            let msg = crate::crypto::open_envelope(&plaintext);

            // Emit as a regular plaintext DM event
            emit_server(
                app_handle,
                server,
                "direct-chat-message",
                serde_json::json!({
                    "from_user_id": from_user_id,
                    "from_username": from_username,
                    "from_account": from_account,
                    "to_user_id": to_user_id,
                    "content": msg.text,
                    "timestamp": timestamp,
                    "message_id": msg.id,
                    "ttl_secs": msg.ttl_secs,
                    "reply_to": msg.extras.reply,
                    "thread": msg.extras.thread,
                    "file": msg.extras.file,
                    "fwd": msg.extras.fwd,
                    "event": msg.extras.event,
                    "encrypted": true,
                }),
            );

            // Flash/blink the window like a poke does (desktop only)
            #[cfg(not(target_os = "android"))]
            if let Some(window) = app_handle.get_webview_window("main") {
                let _ =
                    window.request_user_attention(Some(tauri::UserAttentionType::Informational));
            }
        }
        Err(e) => {
            warn!(from_user_id, "failed to decrypt direct message: {}", e);
            emit_server(
                app_handle,
                server,
                "direct-chat-message",
                serde_json::json!({
                    "from_user_id": from_user_id,
                    "from_username": from_username,
                    "from_account": from_account,
                    "to_user_id": to_user_id,
                    "content": "[encrypted message — decryption failed]",
                    "timestamp": timestamp,
                    "encrypted": true,
                    "decryption_failed": true,
                }),
            );
        }
    }
}

/// A hand-off that came as a direct message, into what the relay-checked frames come to. An
/// ask goes to the front end, whose one rule decides (`answersHandOff`); an answer is taken
/// only from someone we asked.
fn route_sealed(
    sealed: voipc_crypto::Sealed,
    from_user_id: u32,
    from_username: &str,
    signal: &std::sync::Mutex<SignalState>,
    app_handle: &tauri::AppHandle,
    server: &str,
) {
    match sealed {
        voipc_crypto::Sealed::Ask { channel_id } => emit_server(
            app_handle,
            server,
            "channel-history-requested",
            serde_json::json!({"channel_id": channel_id, "from_user_id": from_user_id, "sealed": true}),
        ),
        voipc_crypto::Sealed::Answer {
            channel_id,
            messages,
        } => {
            let now = voipc_crypto::time::now_millis();
            let welcome = signal
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .channels
                .live_answer_wanted(channel_id, from_user_id, now);
            if !welcome {
                debug!(from_user_id, channel_id, "a sealed answer nobody asked for");
                return;
            }
            emit_server(
                app_handle,
                server,
                "channel-history-received",
                serde_json::json!({
                    "channel_id": channel_id,
                    "from_user_id": from_user_id,
                    "from_username": from_username,
                    "messages": messages,
                }),
            );
        }
        voipc_crypto::Sealed::Unreadable => {
            debug!(from_user_id, "a sealed message this build cannot read");
        }
    }
}

/// Decrypt an encrypted channel message and emit it as a plaintext event to the frontend.
#[allow(clippy::too_many_arguments)]
fn handle_encrypted_channel_message(
    channel_id: u32,
    user_id: u32,
    username: &str,
    ciphertext: &[u8],
    timestamp: u64,
    own_user_id: u32,
    own_channel_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    app_handle: &tauri::AppHandle,
    server: &str,
) {
    // Our own message, echoed back. The local copy was shown when it was sent;
    // a second one only has our own sender chain to decrypt with and would
    // land in our archive as "decryption failed". The DM path already skips it.
    if user_id == own_user_id {
        return;
    }
    // A message for a channel we are not in has no business being shown, let
    // alone written to the archive under that channel's name. Checked before
    // the decrypt and not inside it: folding the two together is what turned
    // an ordinary leave racing an in-flight message into an
    // "[encrypted message — decryption failed]" line in the user's archive,
    // with an unread badge and a sound to go with it.
    {
        let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        if !sig.channels.in_channel(own_channel_id, channel_id) {
            debug!(channel_id, "dropped a message for a channel we are not in");
            return;
        }
    }

    let result = tokio::task::block_in_place(|| {
        let mut sig = signal.lock().map_err(|e| format!("signal lock: {e}"))?;
        let stores = sig
            .stores
            .as_mut()
            .ok_or_else(|| "Signal not initialized".to_string())?;

        tokio::runtime::Handle::current()
            .block_on(voipc_crypto::group::decrypt_group_message(
                stores, user_id, channel_id, ciphertext,
            ))
            .map_err(|e| format!("decrypt channel msg: {e}"))
    });

    match result {
        Ok(plaintext) => {
            // The id rides inside the ciphertext, so two members sharing their
            // history of the same conversation agree on what is the same message.
            let msg = crate::crypto::open_envelope(&plaintext);
            emit_server(
                app_handle,
                server,
                "channel-chat-message",
                serde_json::json!({
                    "channel_id": channel_id,
                    "user_id": user_id,
                    "username": username,
                    "content": msg.text,
                    "timestamp": timestamp,
                    "message_id": msg.id,
                    // What the sender says this message's life is. The front
                    // end takes the shorter of this and the channel's own
                    // timer — see expiryFor in chat-rules.ts.
                    "ttl_secs": msg.ttl_secs,
                    "reply_to": msg.extras.reply,
                    "thread": msg.extras.thread,
                    "file": msg.extras.file,
                    "fwd": msg.extras.fwd,
                    "event": msg.extras.event,
                    "encrypted": true,
                }),
            );
        }
        Err(e) => {
            warn!(
                user_id,
                channel_id, "failed to decrypt channel message: {}", e
            );
            emit_server(
                app_handle,
                server,
                "channel-chat-message",
                serde_json::json!({
                    "channel_id": channel_id,
                    "user_id": user_id,
                    "username": username,
                    "content": "[encrypted message — decryption failed]",
                    "timestamp": timestamp,
                    "encrypted": true,
                    "decryption_failed": true,
                }),
            );
        }
    }
}

/// One remote audio stream feeding the mixer: voice per session, or a
/// screen-share audio stream (keyed with [`SCREEN_AUDIO_FLAG`] set).
struct MixSource {
    /// The stream itself — jitter buffer, decoder, the drain after an end of
    /// transmission, surplus shedding, this lane's chain — in l4f-audio, so
    /// the voice bench runs the same code. On the mixer thread's arrival
    /// clock (packets reach it through a hand-over queue).
    lane: l4f_audio::voice_mix::Lane<l4f_audio::mix_thread::ArrivalClock>,
    /// Extra renders of this same voice, in the order the game listed them.
    /// Grown on demand: a chain carries about 22 kB of delay line, so nobody
    /// who is heard once pays for the three they are not.
    layers: Vec<LayerMix>,
    /// This frame's decode, made before the spatial state is locked for the
    /// render (see [`VoiceMixer`]'s `mix`).
    frame: Option<l4f_audio::voice_mix::LaneFrame>,
}

impl MixSource {
    fn new(clock: &l4f_audio::mix_thread::ArrivalClock) -> anyhow::Result<Self> {
        Ok(Self {
            lane: l4f_audio::voice_mix::Lane::with_clock(clock.clone())?,
            layers: Vec::new(),
            frame: None,
        })
    }
}

/// The mixer's per-frame statistics: frames played and concealed, counted
/// as each lane decodes.
struct PlayedLost<'a> {
    played: &'a AtomicU32,
    lost: &'a AtomicU32,
    /// The connection bars' counts, of voice lanes only.
    quality: &'a VoiceQuality,
    /// The lane being decoded is a voice (not a screen-share audio) lane.
    voice: bool,
}

impl l4f_audio::voice_mix::LaneEvents for PlayedLost<'_> {
    fn ready(&mut self) {
        self.played.fetch_add(1, Ordering::Relaxed);
        if self.voice {
            self.quality.frames.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn lost(&mut self, kind: l4f_audio::jitter::PopKind, fec: bool) {
        self.lost.fetch_add(1, Ordering::Relaxed);
        if self.voice {
            self.quality.count_lost(kind, fec);
        }
    }

    fn dred(&mut self) {
        if self.voice {
            self.quality.dred.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn rebuffer(&mut self) {
        if self.voice {
            self.quality.rebuffers.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// What the connection bars show (1.15.0), counted per frame of every voice
/// lane; screen-share audio is not the call. The bars colour by what is
/// heard, `concealed`, and show the network's loss beside it as a number, so
/// a frame the next packet's FEC rebuilt in full no longer reads as a hole
/// (it used to turn the bars yellow at 1 % of scattered loss with nothing
/// audible missing). Read by `get_voice_stats`.
#[derive(Default)]
pub struct VoiceQuality {
    /// Frames a voice lane played: decoded, rebuilt from FEC, or concealed.
    pub frames: AtomicU32,
    /// Of those, concealed (Opus PLC): a lost packet with no FEC to rebuild
    /// it from, and the frames that bridge a packet not here yet.
    pub concealed: AtomicU32,
    /// Of those, frames whose own packet the network lost (a later packet
    /// was already here), whether FEC rebuilt them or not.
    pub network_lost: AtomicU32,
    /// Of the lost frames, rebuilt from a later packet's DRED (1.15.0).
    pub dred: AtomicU32,
    /// Of the lost frames, rebuilt from a later packet: the next one's
    /// in-band FEC, or DRED (the call's stats panel, 1.15 T5.1).
    pub rebuilt: AtomicU32,
    /// Of the concealed frames, the ones that bridged a packet not here yet
    /// (nothing buffered): a stall, not a loss.
    pub stalls: AtomicU32,
    /// Stalls that ran past the bridge: the lane went quiet and buffered
    /// again.
    pub rebuffers: AtomicU32,
    /// Holes the playback device found in the ring (each once, empty reads
    /// after sound included): the crack people hear. Only the stream the
    /// call plays on counts them.
    pub underruns: AtomicU32,
    /// The deepest jitter buffer target of the voice lanes playing now, in
    /// frames (20 ms each); 0 while nobody is heard.
    pub jitter_frames: AtomicU32,
    /// Our own voice's burst protection (1.15.0, T3.3): the step the capture
    /// task's encoder follows, and the policy that picks it from the relay's
    /// `VoiceLossSummary` (protocol 27). An older relay sends none, and our
    /// voice keeps the default step there.
    pub protection: l4f_audio::encoder::ProtectionHandle,
    policy: std::sync::Mutex<l4f_audio::encoder::ProtectionPolicy>,
    /// The relay's last count of our voice lost on the way to it, per
    /// thousand, and when it came (`screenshare::epoch_ms`; 0: never).
    uplink_permille: AtomicU32,
    uplink_at_ms: AtomicU64,
    /// The same summary's listeners of our voice, and of those the ones
    /// with a lossy path from the relay (shown beside the uplink figure).
    listeners: AtomicU32,
    lossy_listeners: AtomicU32,
}

/// The uplink figure stands this long after the relay's last summary (sent
/// once a second while we talk): then nothing is shown, rather than an old
/// number.
const UPLINK_FIGURE_MS: u64 = 3_000;

impl VoiceQuality {
    /// The relay's summary of our voice's last second (protocol 27): the
    /// uplink figure, and the step the encoder follows from now.
    ///
    /// Only this switches the step, so on a relay before 27 our voice never
    /// leaves the default one (review F4): that relay serves the 1.14 browser
    /// page, whose decoder finds no in-band FEC in a DRED-step packet and
    /// would conceal every single loss it now rebuilds. A 27 relay serves the
    /// page that reads it.
    fn on_summary(&self, report: l4f_audio::encoder::LossReport, now_ms: u64) {
        self.uplink_permille
            .store(report.uplink_permille as u32, Ordering::Relaxed);
        self.listeners.store(report.listeners, Ordering::Relaxed);
        self.lossy_listeners
            .store(report.lossy_listeners, Ordering::Relaxed);
        self.uplink_at_ms.store(now_ms, Ordering::Relaxed);
        let mut policy = self.policy.lock().unwrap_or_else(PoisonError::into_inner);
        let was = policy.step();
        let step = policy.report(&report, std::time::Instant::now());
        self.protection.set(step);
        if step != was {
            info!(?step, ?report, "voice burst protection");
        }
    }

    /// Our voice lost on the way to the relay, whole percent, as the relay
    /// last counted it; `None` while no recent count came (an older relay, or
    /// we are not talking).
    pub fn uplink_percent(&self, now_ms: u64) -> Option<u32> {
        let at = self.uplink_at_ms.load(Ordering::Relaxed);
        (at != 0 && now_ms.saturating_sub(at) < UPLINK_FIGURE_MS)
            .then(|| (self.uplink_permille.load(Ordering::Relaxed) + 5) / 10)
    }

    /// The relay's last count of our voice's listeners: (listeners, of
    /// those with a lossy path), while the uplink figure stands.
    pub fn listeners(&self, now_ms: u64) -> Option<(u32, u32)> {
        self.uplink_percent(now_ms).map(|_| {
            (
                self.listeners.load(Ordering::Relaxed),
                self.lossy_listeners.load(Ordering::Relaxed),
            )
        })
    }

    fn count_lost(&self, kind: l4f_audio::jitter::PopKind, fec: bool) {
        use l4f_audio::jitter::PopKind;
        self.frames.fetch_add(1, Ordering::Relaxed);
        if fec {
            self.rebuilt.fetch_add(1, Ordering::Relaxed);
        } else {
            self.concealed.fetch_add(1, Ordering::Relaxed);
            if kind == PopKind::StallPlc {
                self.stalls.fetch_add(1, Ordering::Relaxed);
            }
        }
        if matches!(kind, PopKind::LostGap | PopKind::LostResync) {
            self.network_lost.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// One extra render of a source: the same decoded frame, mixed again through
/// its own chain, with its own placement, ear and delay.
#[derive(Default)]
struct LayerMix {
    chain: l4f_audio::mixer::SourceChain,
    /// Frames held back by `delay_frames`; empty while the layer is not
    /// delayed, which is the common case and costs nothing.
    ring: VecDeque<Vec<f32>>,
}

impl LayerMix {
    /// Put this frame into the delay line and take out whichever one is now
    /// due. `None` means nothing to play yet: the line is still filling, or —
    /// with `pcm` `None` — it has drained after the speaker stopped.
    ///
    /// A delay of zero keeps no line at all, so the overwhelmingly common
    /// layer costs one branch.
    fn delayed(&mut self, pcm: Option<&[f32]>, delay_frames: u8) -> Option<Vec<f32>> {
        if delay_frames == 0 {
            self.ring.clear();
            return None;
        }
        if let Some(pcm) = pcm {
            self.ring.push_back(pcm.to_vec());
        }
        // A shorter delay takes effect now, not at the next pause. The line
        // pops exactly one frame per push, so without this it keeps whatever
        // length it grew to and the layer stays late for the rest of the
        // sentence. Dropping the surplus is a cut, which is what asking for a
        // shorter delay means.
        while self.ring.len() > delay_frames as usize + 1 {
            self.ring.pop_front();
        }
        if self.ring.len() > delay_frames as usize || (pcm.is_none() && !self.ring.is_empty()) {
            self.ring.pop_front()
        } else {
            None
        }
    }
}

/// Mix one source's extra renders into this frame, and say whether any of them
/// put anything there.
///
/// `pcm` is the frame just decoded, or `None` when the speaker has nothing to
/// play — a delayed layer still owes whatever is in its line, which is exactly
/// how a radio double outlives the voice that caused it.
#[allow(clippy::too_many_arguments)]
fn mix_layers(
    layers: &mut Vec<LayerMix>,
    specs: &[l4f_audio::spatial::Source],
    sp: &crate::app_state::SpatialState,
    stereo: &mut [f32],
    pcm: Option<&[f32]>,
    vol: f32,
    drained: bool,
    deafened: bool,
    water: u8,
    reverb: u8,
    now: std::time::Instant,
) -> bool {
    // A game adds and drops layers between ticks. Resizing here is also what
    // frees the chains of a layer it dropped; its reverb tail goes with it,
    // which is the price of not keeping a chain per layer anyone ever had.
    if layers.len() != specs.len() {
        layers.resize_with(specs.len(), LayerMix::default);
    }
    let mut played = false;
    for (layer, spec) in layers.iter_mut().zip(specs) {
        let delayed = layer.delayed(pcm, spec.delay_frames);
        let frame = if spec.delay_frames == 0 {
            pcm
        } else {
            delayed.as_deref()
        };
        match frame {
            Some(f) if !deafened => {
                let g = sp.render_gains(spec, now);
                layer.chain.render(
                    stereo,
                    f,
                    (g.l * vol, g.r * vol),
                    g.lp_a,
                    spec.fx,
                    water,
                    reverb,
                );
                played = true;
            }
            // Nothing this frame: close the squelch and let the tail run.
            // Deafened decodes and drops, exactly as the base render does.
            _ => {
                let mut nothing: [f32; 0] = [];
                let out: &mut [f32] = if deafened { &mut nothing } else { stereo };
                if layer.chain.stop(out, spec.fx, drained, water, reverb) {
                    played = true;
                }
            }
        }
    }
    played
}

/// Set on the key of screen-share audio sources (session_ids are small counters).
const SCREEN_AUDIO_FLAG: u32 = 0x8000_0000;

type MixSources = HashMap<u32, MixSource>;

/// Most sources the mixer holds at once — talkers and shares heard in the
/// last [`l4f_audio::voice_mix::SOURCE_IDLE_PRUNE`]. The session id a source is keyed by is not
/// covered by the media encryption, so a relay rewriting it could otherwise
/// make one valid packet into a decoder each, without end.
const MAX_MIX_SOURCES: usize = 256;

/// True at most once a second per `last`: a line per packet is fifty a
/// second per speaker while a key is missing — every join, until it arrives.
fn log_due(last: &mut Option<std::time::Instant>) -> bool {
    let now = std::time::Instant::now();
    if last.is_some_and(|t| now.duration_since(t) < std::time::Duration::from_secs(1)) {
        return false;
    }
    *last = Some(now);
    true
}

/// Whether the mixer is at [`MAX_MIX_SOURCES`]; says so once a second.
fn full_sources(map: &HashMap<u32, MixSource>, log: &mut Option<std::time::Instant>) -> bool {
    let full = map.len() >= MAX_MIX_SOURCES;
    if full && log_due(log) {
        warn!(
            sources = map.len(),
            "mixer is full, dropping audio from a new source"
        );
    }
    full
}

/// The voice mixer of one connection, run by `l4f_audio::mix_thread` on a
/// thread of its own (1.15; a task on the shared runtime until then). The
/// thread owns the loop: device-clocked, it asks for a frame whenever the
/// playback ring has room, and opens, closes and rebuilds the playback
/// stream (on its device thread) when `playback_restart` is set (device
/// error or output device change). This is the frame: take what the receive
/// task handed over, pull, decode and mix one 20ms frame per source
/// (FEC/PLC on loss), with per-user and master gain, placement and effects.
///
/// Holds a stream only while this connection has voice, or runs the settings
/// panel's spatial test. One stream per open server was that many low-latency
/// streams on one device — on Android, battery and fast-track budget — and
/// every mixer drained the process-wide underrun statistics, stealing the
/// voice stream's readings. With no stream it keeps its 20 ms clock, so the
/// jitter buffers still drain.
///
/// Pulled by the device rather than driven by a timer: a 20ms `interval` and
/// the device clock drift against each other, and cpal's ALSA backend asks for
/// every free frame per wake (25ms periods, more when the thread woke late),
/// so a timer-fed ring sits one late tick away from a hole at all times. That
/// hole is zero-filled into the device buffer, which is the crack people hear.
struct VoiceMixer {
    /// What the receive task handed over, in arrival order.
    inbox: l4f_audio::mix_thread::HandoverRx,
    /// The lanes' clock: a packet's arrival time while it is pushed.
    clock: l4f_audio::mix_thread::ArrivalClock,
    /// Per-user jitter buffers + decoders, and screen-share audio.
    sources: MixSources,
    /// Ends of transmission a lane took: the receive task turns that
    /// talker's speaking indicator off.
    eot_taken: mpsc::UnboundedSender<u32>,
    is_deafened: Arc<AtomicBool>,
    user_volumes: Arc<std::sync::Mutex<HashMap<u32, f32>>>,
    user_fx: Arc<std::sync::Mutex<HashMap<u32, crate::app_state::LaneFx>>>,
    source_levels: Arc<std::sync::Mutex<HashMap<u32, f32>>>,
    spatial: Arc<std::sync::Mutex<crate::app_state::SpatialState>>,
    master_volume: Arc<AtomicU32>,
    voice_frames_played: Arc<AtomicU32>,
    voice_frames_lost: Arc<AtomicU32>,
    voice_quality: Arc<VoiceQuality>,
    app_handle: tauri::AppHandle,
    is_voice: Arc<AtomicBool>,
    #[cfg(not(target_os = "android"))]
    echo_reference: Arc<l4f_audio::echo::EchoReference>,
    error_emitted: bool,
    decode_log: Option<std::time::Instant>,
    source_log: Option<std::time::Instant>,
    /// One frame of the settings panel's spatial test, when it runs
    test_frame: Vec<f32>,
}

impl VoiceMixer {
    /// Push what the receive task handed over into the lanes, in arrival
    /// order and at its arrival time (the jitter buffer's timing rules read
    /// it), before the frame that plays it.
    fn take_handover(&mut self) {
        use l4f_audio::mix_thread::Inbound;
        let Self {
            inbox,
            clock,
            sources,
            eot_taken,
            source_log,
            ..
        } = self;
        while let Some(arrival) = inbox.try_recv() {
            clock.at(arrival.at, || match arrival.item {
                Inbound::Voice {
                    key,
                    sequence,
                    opus,
                } => {
                    if let Some(src) = mix_source(sources, key, clock, source_log) {
                        src.lane.push_voice(sequence, opus);
                    }
                }
                Inbound::Screen {
                    key,
                    sequence,
                    opus,
                } => {
                    if let Some(src) = mix_source(sources, key, clock, source_log) {
                        src.lane.push_screen(sequence, opus);
                    }
                }
                // Mark EOT — the lane resets the jitter buffer after draining
                // the buffered tail (an immediate reset would clip the end of
                // the last word). The decoder stays alive for continuity
                // across bursts. A repeated or stale copy is not news: the
                // lane ignores it, and so does the speaking indicator (a late
                // copy would blink a talker who already went on).
                Inbound::Eot { key, next } => {
                    let taken = sources
                        .get_mut(&key)
                        .is_none_or(|src| src.lane.end_of_transmission_at(next));
                    if taken {
                        let _ = eot_taken.send(key);
                    }
                }
            });
        }
    }
}

/// The source `key` (a session, or a screen share's flagged key), made on its
/// first packet, unless the mixer is full.
fn mix_source<'a>(
    map: &'a mut MixSources,
    key: u32,
    clock: &l4f_audio::mix_thread::ArrivalClock,
    log: &mut Option<std::time::Instant>,
) -> Option<&'a mut MixSource> {
    if !map.contains_key(&key) && full_sources(map, log) {
        return None;
    }
    match map.entry(key) {
        std::collections::hash_map::Entry::Occupied(e) => Some(e.into_mut()),
        std::collections::hash_map::Entry::Vacant(v) => match MixSource::new(clock) {
            Ok(s) => Some(v.insert(s)),
            Err(e) => {
                warn!("Failed to create Opus decoder for source {key:#x}: {e}");
                None
            }
        },
    }
}

impl l4f_audio::mix_thread::MixHost for VoiceMixer {
    fn wanted(&mut self) -> bool {
        let testing = match self.spatial.lock() {
            Ok(s) => s.test.is_some(),
            Err(poisoned) => poisoned.into_inner().test.is_some(),
        };
        self.is_voice.load(Ordering::Relaxed) || testing
    }

    fn mix(&mut self, stereo: &mut [f32], wanted: bool) {
        use l4f_audio::voice_mix::LaneFrame;
        self.take_handover();

        // Pull, decode and mix one frame per source. Each source's gain ramp
        // state stays with its own chain — a per-frame gain step would click.
        // Silent while nobody listens here. Every lane's gain ramps to it over
        // one frame, so the old room fades out instead of being played on top
        // of the new one, and the stream closes on silence rather than being
        // cut from under live speech — that cut would click.
        let master = if wanted {
            f32::from_bits(self.master_volume.load(Ordering::Relaxed))
        } else {
            0.0
        };
        let deafened = self.is_deafened.load(Ordering::Relaxed);
        let volumes = self
            .user_volumes
            .lock()
            .map(|v| v.clone())
            .unwrap_or_default();
        let listener_fx = self.user_fx.lock().map(|v| v.clone()).unwrap_or_default();

        // Every lane's next frame first, before the spatial state is locked:
        // the drain after an end of transmission, the pop, FEC/PLC, and
        // surplus shedding (l4f-audio's Lane, shared with the voice bench).
        // The receive task locks the spatial state for every position beacon,
        // and must not wait behind the decodes (1.15, review F3).
        self.sources.retain(|_, s| s.lane.is_active());
        {
            // Played and concealed frames, counted as each lane decodes
            let mut played_lost = PlayedLost {
                played: &self.voice_frames_played,
                lost: &self.voice_frames_lost,
                quality: &self.voice_quality,
                voice: true,
            };
            // The deepest voice lane's target, for the call's stats panel
            let mut jitter_frames = 0;
            for (&key, src) in self.sources.iter_mut() {
                played_lost.voice = key & SCREEN_AUDIO_FLAG == 0;
                src.frame = Some(src.lane.next_frame(&mut played_lost));
                if played_lost.voice {
                    jitter_frames = jitter_frames.max(src.lane.jitter().target());
                }
            }
            self.voice_quality
                .jitter_frames
                .store(jitter_frames as u32, Ordering::Relaxed);
        }

        // Then the render, under the spatial state: placements, effects and
        // layers. Its writers (room drags, SDK updates, beacons) hold it for
        // microseconds; the render holds it for the gains and the chains,
        // never across a decode.
        let mut sp = match self.spatial.lock() {
            Ok(s) => s,
            Err(poisoned) => poisoned.into_inner(),
        };
        let sdk_room = sp.sdk_room();

        // Rebuilt from scratch each frame: an entry left behind by a pruned
        // source would light a meter for somebody who is no longer here.
        let mut levels: Vec<(u32, f32)> = Vec::new();
        // One clock for the whole frame: every glide is read against it
        let now = std::time::Instant::now();
        {
            for (&key, src) in self.sources.iter_mut() {
                let is_screen_audio = key & SCREEN_AUDIO_FLAG != 0;
                let user_id = key & !SCREEN_AUDIO_FLAG;
                // This lane's own controls, or the game's while it drives the
                // mix; a screen share is never given an effect.
                let local = if is_screen_audio || sp.sdk_active {
                    None
                } else {
                    listener_fx.get(&user_id).copied()
                };
                let fx = if is_screen_audio {
                    l4f_audio::spatial::Effect::None
                } else {
                    local.map_or_else(|| sp.effect_for(user_id), |l| l.effect)
                };
                // A game that says the listener is in a cave puts every lane in
                // it; otherwise each lane carries its own.
                let (water, reverb) = match sdk_room {
                    Some(room) if !is_screen_audio => room,
                    _ => local.map_or((0, 0), |l| (l.water, l.reverb)),
                };

                // The lane's next frame, decoded above
                let pcm = match src
                    .frame
                    .take()
                    .unwrap_or(LaneFrame::Silent { drained: false })
                {
                    // Nothing to play: a radio closes its squelch, at once on
                    // an end-of-transmission and after a pause otherwise
                    LaneFrame::Silent { drained } => {
                        let mut nothing: [f32; 0] = [];
                        let out: &mut [f32] = if deafened { &mut nothing } else { stereo };
                        src.lane.chain.stop(out, fx, drained, water, reverb);
                        // A delayed layer still owes what is in its line: the
                        // radio double outlives the voice that caused it.
                        let vol = volumes.get(&user_id).copied().unwrap_or(1.0) * master;
                        mix_layers(
                            &mut src.layers,
                            sp.layers_for(user_id),
                            &sp,
                            stereo,
                            None,
                            vol,
                            drained,
                            deafened,
                            water,
                            reverb,
                            now,
                        );
                        continue;
                    }
                    LaneFrame::Error(e) => {
                        if log_due(&mut self.decode_log) {
                            warn!("Opus decode error from source {:#x}: {}", key, e);
                        }
                        continue;
                    }
                    LaneFrame::Pcm(pcm) => pcm,
                };
                // A frame to play means no end of transmission drained here
                let drained = false;
                if deafened {
                    continue; // decoded to keep the Opus state, then dropped
                }

                let vol = volumes.get(&user_id).copied().unwrap_or(1.0) * master;
                let g = sp.gains_for(user_id, is_screen_audio, now);
                // The listener's own muffle is the filter only, never a level
                // cut: the volume slider sits right beside it in the panel.
                let lp_a = match local {
                    Some(l) if l.muffle > 0 => {
                        g.lp_a.min(l4f_audio::spatial::muffle_lp_a(l.muffle))
                    }
                    _ => g.lp_a,
                };
                src.lane.chain.render(
                    stereo,
                    &pcm,
                    (g.l * vol, g.r * vol),
                    lp_a,
                    fx,
                    water,
                    reverb,
                );
                // Then again, once per extra way this voice is being heard.
                // The meter stays on the base render: one person, one strip.
                mix_layers(
                    &mut src.layers,
                    sp.layers_for(user_id),
                    &sp,
                    stereo,
                    Some(&pcm),
                    vol,
                    drained,
                    deafened,
                    water,
                    reverb,
                    now,
                );
                if !is_screen_audio {
                    levels.push((user_id, src.lane.chain.mix.level));
                }
            }
        }

        if let Ok(mut map) = self.source_levels.lock() {
            map.clear();
            map.extend(levels.iter().copied());
        }

        // The settings panel's spatial test: a synthetic voice on the test
        // orbit, rendered by the same gains() and the same ramped mix as a
        // real speaker. Always relative to the default listener — the test is
        // about the headphones, not about where the user stands in the room —
        // and it honours the spatial-audio toggle, so flipping that while it
        // runs is the A/B comparison.
        let spatial_enabled = sp.enabled;
        let mut test_finished = false;
        if let Some(test) = sp.test.as_mut() {
            if deafened {
                // Phase frozen: undeafening resumes without a click
                test_finished = test.stopping;
            } else {
                self.test_frame
                    .resize(l4f_audio::format::OPUS_FRAME_SIZE, 0.0);
                l4f_audio::spatial::test_voice_frame(test.sample, &mut self.test_frame);
                test.sample += self.test_frame.len() as u64;
                let (target, lp_a) = test.frame_target(
                    spatial_enabled,
                    master,
                    test.started.elapsed().as_secs_f32(),
                );
                l4f_audio::mixer::mix_source_stereo(
                    stereo,
                    &self.test_frame,
                    &mut test.mix,
                    target,
                    lp_a,
                );
                test_finished = test.stopping;
            }
        }
        if test_finished {
            sp.test = None;
        }
        drop(sp);
    }

    /// The echo canceller gets exactly what plays — from the mixer that is
    /// feeding a device: every connection runs one.
    fn played(&mut self, _played: &[f32], _queued: usize) {
        #[cfg(not(target_os = "android"))]
        self.echo_reference.push_stereo_queued(_played, _queued);
    }

    fn opened(&mut self, rate: u32) {
        // New speakers have their own latency (and the old ring's unplayed
        // cushion sits in the reference): the echo canceller measures and
        // learns afresh (op F11; FA-2 F4)
        #[cfg(not(target_os = "android"))]
        self.echo_reference.clear();
        info!("playback stream (re)started at {}Hz", rate);
        if self.error_emitted {
            self.error_emitted = false;
            let _ = self.app_handle.emit("audio-device-restored", ());
        }
    }

    fn underruns(&mut self, gaps: u32) {
        self.voice_quality
            .underruns
            .fetch_add(gaps, Ordering::Relaxed);
    }

    fn open_failed(&mut self, error: &anyhow::Error) {
        warn!("playback restart failed (retrying): {}", error);
        if !self.error_emitted {
            self.error_emitted = true;
            let _ = self.app_handle.emit(
                "audio-device-error",
                serde_json::json!({"error": error.to_string(), "retrying": true}),
            );
        }
    }
}

/// Encrypt and send one position beacon for this client.
///
/// Positions ride the media path like voice: AES-256-GCM under the channel
/// key, so the relay carries 39 opaque bytes and learns nothing but that a
/// member is sharing a position. They have their own sequence counter because
/// the AAD's packet-type byte puts them in their own nonce domain, and because
/// gaps in the voice counter would look like packet loss to receivers.
///
/// Best effort: a full queue or a missing key drops the beacon, and the next
/// one (or the 1 s keepalive) carries the position instead.
fn send_position_parts(
    voice_tx: &mpsc::Sender<Vec<u8>>,
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    session_id: u32,
    channel_id: &AtomicU32,
    position_sequence: &AtomicU32,
    pos: [f32; 3],
) {
    let (key, stream_id) = {
        let guard = match media_key.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        match guard.current() {
            Some(k) => (k.clone(), guard.stream_id()),
            None => return, // no channel key yet
        }
    };

    let sequence = position_sequence.fetch_add(1, Ordering::Relaxed);
    let aad = voipc_crypto::build_aad(
        channel_id.load(Ordering::Relaxed),
        VoicePacketType::Position as u8,
        session_id,
    );
    let payload = PositionPayload {
        x: pos[0],
        y: pos[1],
        z: pos[2],
    };
    let encrypted = match voipc_crypto::media_encrypt(
        &key,
        stream_id,
        sequence,
        0,
        &aad,
        &payload.to_bytes(),
    ) {
        Ok(bytes) => bytes,
        Err(e) => {
            warn!("position encryption failed: {e}");
            return;
        }
    };
    let packet = VoicePacket::position(session_id, sequence, key.key_id, stream_id, encrypted);
    let _ = voice_tx.try_send(packet.to_bytes());
}

/// How often the beacon task looks at our position: a move is announced on the
/// next tick, so a drag can never exceed ten beacons a second.
const POSITION_TICK: std::time::Duration = std::time::Duration::from_millis(100);
/// Re-announce even a position that has not moved this often, so a member who
/// joins later converges.
const POSITION_KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(1);

/// Sends our position while we are syncing it: within 100 ms of a move, and
/// once a second regardless.
///
/// Beacons are unreliable datagrams and a member who joins later has missed
/// every earlier one, so the keepalive is what makes the room converge.
async fn position_beacon_task(
    spatial: Arc<std::sync::Mutex<crate::app_state::SpatialState>>,
    voice_tx: mpsc::Sender<Vec<u8>>,
    media_key: Arc<std::sync::Mutex<MediaKeyRing>>,
    session_id: u32,
    channel_id: Arc<AtomicU32>,
    position_sequence: Arc<AtomicU32>,
) {
    let mut interval = tokio::time::interval(POSITION_TICK);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_sent = tokio::time::Instant::now() - POSITION_KEEPALIVE;
    loop {
        tokio::select! {
            _ = interval.tick() => {
                let pos = {
                    let mut sp = match spatial.lock() {
                        Ok(s) => s,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    if !sp.sync || sp.mode == ProximityMode::Off {
                        continue;
                    }
                    // A move goes out on the next tick (≤10/s, the rate the
                    // server relays); otherwise the keepalive carries it.
                    //
                    // While a game is beaconing, every tick goes out whether
                    // the player moved or not. The relay cannot read a
                    // position, but it can count packets — and "ten a second
                    // while walking, one a second while still" tells it when
                    // each member is moving and when they are away from the
                    // keyboard. A constant cadence tells it nothing.
                    let due =
                        sp.beacon || sp.dirty || last_sent.elapsed() >= POSITION_KEEPALIVE;
                    if !due {
                        continue;
                    }
                    sp.dirty = false;
                    sp.listener.pos
                };
                last_sent = tokio::time::Instant::now();
                send_position_parts(
                    &voice_tx,
                    &media_key,
                    session_id,
                    &channel_id,
                    &position_sequence,
                    pos,
                );
            }
            // The link is gone (its datagram sender ended)
            _ = voice_tx.closed() => return,
        }
    }
}

/// Voice / screen-audio packets → QUIC datagrams (unreliable and unordered,
/// like the UDP they replace).
async fn datagram_sender_task(connection: Connection, mut rx: mpsc::Receiver<Vec<u8>>) {
    let mut warned_oversize = false;
    while let Some(data) = rx.recv().await {
        match connection.send_datagram(data) {
            Ok(()) => {}
            Err(SendDatagramError::TooLarge) => {
                if !warned_oversize {
                    warned_oversize = true;
                    warn!(
                        "media packet exceeds the datagram limit ({:?}) — dropped",
                        connection.max_datagram_size()
                    );
                }
            }
            Err(SendDatagramError::UnsupportedByPeer) => {
                error!("server does not accept datagrams — media disabled");
                return;
            }
            Err(SendDatagramError::NotConnected) => return,
        }
    }
}

/// Video fragments → one unidirectional stream per frame, each fragment
/// prefixed with its u16-BE length (fragments exceed the datagram MTU).
/// Mirror of the server's stream writer.
async fn video_stream_sender_task(connection: Connection, mut rx: mpsc::Receiver<Vec<u8>>) {
    let mut grouper = FrameGrouper::default();
    let mut stream: Option<SendStream> = None;
    while let Some(packet) = rx.recv().await {
        let Some(place) = grouper.place(&packet) else {
            continue;
        };
        if place.new_frame {
            finish_frame(stream.take()).await;
            stream = match connection.open_uni().await {
                Ok(opening) => match opening.await {
                    Ok(stream) => Some(stream),
                    Err(e) => {
                        warn!("video stream refused: {}", e);
                        None
                    }
                },
                Err(e) => {
                    info!("video stream open ended: {}", e);
                    return;
                }
            };
        }
        // No stream: the frame's opening failed or an earlier write did;
        // drop the rest of this frame, viewers request a keyframe.
        let Some(current) = stream.as_mut() else {
            continue;
        };
        let len = (packet.len() as u16).to_be_bytes();
        if current.write_all(&len).await.is_err() || current.write_all(&packet).await.is_err() {
            stream = None;
            continue;
        }
        if place.last {
            finish_frame(stream.take()).await;
        }
    }
}

/// FIN a frame stream without waiting for the peer's ack (`shutdown` is
/// quinn's synchronous finish; wtransport's `finish` would cost one RTT per frame).
async fn finish_frame(stream: Option<SendStream>) {
    if let Some(mut stream) = stream {
        let _ = stream.shutdown().await;
    }
}

/// Voice / screen-audio packets → the TCP fallback's datagram lane, which
/// goes out ahead of everything else. A full lane drops the packet, like
/// the UDP these replace, and its writer drops what waited too long.
async fn tunnel_datagram_task(
    lane: crate::transport::DatagramLane,
    mut rx: mpsc::Receiver<Vec<u8>>,
) {
    while let Some(data) = rx.recv().await {
        if let Err(mpsc::error::TrySendError::Closed(_)) = lane.try_send(data) {
            return;
        }
    }
}

/// Video fragments → the TCP fallback's video lane. It waits for room, so
/// a slow uplink backs up into video_tx, where the encoder sees it as loss
/// and steps the share down (screenshare::FrameProcessor).
async fn tunnel_video_task(lane: mpsc::Sender<Vec<u8>>, mut rx: mpsc::Receiver<Vec<u8>>) {
    while let Some(packet) = rx.recv().await {
        if lane.send(packet).await.is_err() {
            return;
        }
    }
}

/// A viewer's loss report counts for this long; older ones are pruned before
/// the majority is counted (viewers report every 2 s).
const LOSS_REPORT_TTL_MS: u64 = 2_000;

/// Whether enough of the current viewers report loss to step the share down.
/// With no viewer count yet (nothing received), a single report is enough.
fn majority_reached(reporters: usize, viewers: u32) -> bool {
    reporters as u32 >= viewers.div_ceil(2).max(1)
}

/// A relay's loss summary for our share (`VideoLossSummary`, past 8 viewers, at most once
/// a second): how many of its `viewers` reported loss lately. A majority steps the share
/// down, as a majority of single reports does below that. Whether it did.
fn loss_summary_steps_down(
    reporters: u32,
    viewers: u32,
    share_loss_ms: &AtomicU64,
    now: u64,
) -> bool {
    let due = majority_reached(reporters as usize, viewers);
    if due {
        share_loss_ms.store(now, Ordering::Relaxed);
    }
    due
}

/// One second of this connection's QUIC path statistics.
#[derive(Clone, Copy, Default)]
struct PathSample {
    rtt: std::time::Duration,
    lost_packets: u64,
    sent_packets: u64,
}

/// Whether our own uplink looks congested between two samples: real packet loss,
/// or an RTT well above the session's minimum (a queue building somewhere on the
/// path). cwnd is deliberately not used — quinn's is app-limited most of the
/// time, so it stays small and would read as congestion whenever we send little.
/// bernd: a fixed 1% loss floor rather than a loss estimator; if shares still
/// step down on healthy links, switch to ECN (`PathStats::congestion_events`).
fn congested(prev: &PathSample, cur: &PathSample, min_rtt: std::time::Duration) -> bool {
    let lost = cur.lost_packets.saturating_sub(prev.lost_packets);
    let sent = cur.sent_packets.saturating_sub(prev.sent_packets);
    if lost > 0 && lost * 100 >= sent {
        return true;
    }
    cur.rtt > (min_rtt * 2).max(min_rtt + std::time::Duration::from_millis(100))
}

/// Watches our own path stats while sharing: congestion on the way *to* the
/// server never reaches the viewers' loss reports, it only shows up once the
/// send queue is already a second deep. A hit here feeds the same `share_loss_ms`
/// the encoder's ladder reads.
async fn congestion_task(
    connection: Connection,
    screen_share_active: Arc<AtomicBool>,
    share_loss_ms: Arc<AtomicU64>,
) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut prev = PathSample::default();
    let mut min_rtt = std::time::Duration::MAX;
    let mut reported = false;
    loop {
        tokio::select! {
            _ = interval.tick() => {
                let path = connection.quic_connection().stats().path;
                let cur = PathSample {
                    rtt: path.rtt,
                    lost_packets: path.lost_packets,
                    sent_packets: path.sent_packets,
                };
                min_rtt = min_rtt.min(cur.rtt);
                if !screen_share_active.load(Ordering::Relaxed) {
                    prev = cur;
                    reported = false;
                    continue;
                }
                if congested(&prev, &cur, min_rtt) {
                    share_loss_ms.store(screenshare::epoch_ms(), Ordering::Relaxed);
                    if !reported {
                        reported = true;
                        info!(
                            rtt_ms = cur.rtt.as_millis() as u64,
                            min_rtt_ms = min_rtt.as_millis() as u64,
                            lost = cur.lost_packets.saturating_sub(prev.lost_packets),
                            sent = cur.sent_packets.saturating_sub(prev.sent_packets),
                            "own uplink congested — stepping the share down"
                        );
                    }
                } else if reported {
                    reported = false;
                    info!("own uplink recovered");
                }
                prev = cur;
            }
            _ = connection.closed() => return,
        }
    }
}

/// A ping on the media path every 10 s, its sequence our send time — the
/// browser's keepalive too. The server answers it with a pong, whose round
/// trip `datagram_receiver_task` shows as the latency. The same on either
/// transport, and on the TCP fallback it is also what keeps the tunnel from
/// looking idle (transport.rs `TUNNEL_IDLE_TIMEOUT`).
async fn latency_task(voice_tx: mpsc::Sender<Vec<u8>>, session_id: u32) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(10));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        let ping = VoicePacket::ping(session_id, screenshare::epoch_ms() as u32).to_bytes();
        if let Err(mpsc::error::TrySendError::Closed(_)) = voice_tx.try_send(ping) {
            return;
        }
    }
}

/// A received media packet opened under the key it names, as every receive site opens one:
/// in a room under the group key its sender's own, derived from the seat the roster gives
/// `sid` and the packet's stream (`MediaKeyRing::get_for`, plan part 5); otherwise the room's
/// key of that generation. `None`: no such key is held.
#[allow(clippy::too_many_arguments)]
pub(crate) fn open_media(
    ring: &mut MediaKeyRing,
    channel_id: u32,
    packet_type: u8,
    sid: u32,
    stream: u32,
    key_id: u16,
    (sequence, extra): (u32, u32),
    ciphertext: &[u8],
) -> Option<anyhow::Result<Vec<u8>>> {
    let key = ring.get_for(channel_id, sid, stream, key_id)?;
    let aad = voipc_crypto::build_aad(channel_id, packet_type, sid);
    Some(voipc_crypto::media_decrypt(
        key, stream, sequence, extra, &aad, ciphertext,
    ))
}

/// Server → client datagrams: voice (0x05), end-of-transmission (0x02) and
/// screen-share audio (0x15), decrypted and fed to the mixer's per-source
/// jitter buffers; also drives the speaking indicator, and turns the pong to
/// our keepalive ping (0x04) into the latency display. Video arrives on its
/// own (`video_stream_receiver_task`). `tunnel`: the link is the TCP fallback,
/// which the latency display says. `edge`: the watched share's screen audio when it
/// comes from a media edge, which goes the same way as the relay's.
#[allow(clippy::too_many_arguments)]
async fn datagram_receiver_task(
    mut input: DatagramIn,
    mut edge: edge_view::EdgeIn<bytes::Bytes>,
    tunnel: bool,
    app_handle: tauri::AppHandle,
    mix_in: l4f_audio::mix_thread::HandoverTx,
    mut eot_taken: mpsc::UnboundedReceiver<u32>,
    screen_audio_recv_count: Arc<AtomicU32>,
    media_key: Arc<std::sync::Mutex<MediaKeyRing>>,
    channel_id: Arc<AtomicU32>,
    spatial: Arc<std::sync::Mutex<crate::app_state::SpatialState>>,
    server: Arc<str>,
    is_voice: Arc<AtomicBool>,
) {
    use l4f_audio::mix_thread::Inbound;
    // A game hears who talks only in the call it is placing people in
    let in_voice = || is_voice.load(Ordering::Relaxed);
    let mut recv_count: u64 = 0;
    let (mut key_log, mut decrypt_log, mut source_log) = (None, None, None);
    // Track last voice packet time per user for speaking timeout
    let mut last_voice_time: HashMap<u32, std::time::Instant> = HashMap::new();
    let mut speaking_timeout = tokio::time::interval(std::time::Duration::from_millis(300));
    speaking_timeout.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    const SPEAKING_TIMEOUT_MS: u128 = 500;

    loop {
        tokio::select! {
            // Cancel-safe, so the speaking sweep may win the race (edge_view::merged)
            received = edge_view::merged(input.recv(), &mut edge) => {
                let Some(datagram) = received else {
                    break;
                };
                let buf: &[u8] = &datagram;
                let n = buf.len();
                if n == 0 {
                    continue;
                }
                recv_count += 1;
                let packet_type = buf[0];

                if recv_count == 1 {
                    info!("media path established: first datagram type=0x{:02x} len={}", packet_type, n);
                }

                match packet_type {
                    // Encrypted voice only. Plaintext types (0x01, 0x10-0x12)
                    // are never produced by a keyed client and are dropped on
                    // receive so nothing unauthenticated can reach the mixer.
                    0x05 => {
                        let header_size = voipc_protocol::voice::ENCRYPTED_VOICE_HEADER_SIZE;
                        if n < header_size {
                            continue;
                        }
                        let session_id =
                            u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]);
                        let sequence =
                            u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]);

                        // The key generation and the sender's own nonce prefix,
                        // both from the packet: a rotation leaves packets in
                        // flight under the old key_id, and every sender has its
                        // own stream_id under the one channel key.
                        let key_id = u16::from_be_bytes([buf[9], buf[10]]);
                        let stream_id =
                            u32::from_be_bytes([buf[11], buf[12], buf[13], buf[14]]);

                        let opened = open_media(
                            &mut media_key.lock().unwrap_or_else(PoisonError::into_inner),
                            channel_id.load(Ordering::Relaxed),
                            0x05,
                            session_id,
                            stream_id,
                            key_id,
                            (sequence, 0),
                            &buf[header_size..n],
                        );
                        let opus_data: Vec<u8> = match opened {
                            Some(Ok(decrypted)) => decrypted,
                            Some(Err(e)) => {
                                if log_due(&mut decrypt_log) {
                                    warn!(
                                        "Voice decryption failed from session {}: {}",
                                        session_id, e
                                    );
                                }
                                continue;
                            }
                            None => {
                                if log_due(&mut key_log) {
                                    warn!("Received encrypted voice but no media key available");
                                }
                                continue;
                            }
                        };

                        // Hand it to the mixer's thread, which pushes it into
                        // the per-user jitter buffer (in arrival order, at
                        // its arrival time) before its next 20ms frame: no
                        // wait on the mixer, whatever it is decoding
                        if !mix_in.send(Inbound::Voice {
                            key: session_id,
                            sequence,
                            opus: opus_data,
                        }) {
                            if log_due(&mut source_log) {
                                warn!("the voice mixer is not taking packets, dropping audio");
                            }
                            continue;
                        }
                        // As many talkers as the mixer holds sources: a relay
                        // rewriting session ids lights no more than that
                        if !last_voice_time.contains_key(&session_id)
                            && last_voice_time.len() >= MAX_MIX_SOURCES
                        {
                            continue;
                        }

                        // Edge-triggered speaking indicator: emit only on the
                        // first packet of a burst (the 300ms sweep and an end
                        // of transmission the lane took emit speaking:false
                        // and clear the entry)
                        if last_voice_time
                            .insert(session_id, std::time::Instant::now())
                            .is_none()
                        {
                            emit_server(
                                &app_handle,
                                &server,
                                "user-speaking",
                                serde_json::json!({"user_id": session_id, "speaking": true}),
                            );
                            if in_voice() {
                                app_handle.state::<AppState>().sdk_event(SdkEvent::Talk {
                                    user_id: session_id,
                                    speaking: true,
                                });
                            }
                        }
                    }
                    // Position beacon from a member who syncs their position
                    0x06 => {
                        let header_size = voipc_protocol::voice::ENCRYPTED_VOICE_HEADER_SIZE;
                        if n != voipc_protocol::voice::POSITION_PACKET_SIZE {
                            continue;
                        }
                        // Before the decrypt, not after: while our own layout
                        // is authoritative we are going to throw this away,
                        // and a member beaconing at us costs an AES-GCM open
                        // per packet if we find that out too late.
                        {
                            let sp = match spatial.lock() {
                                Ok(s) => s,
                                Err(poisoned) => poisoned.into_inner(),
                            };
                            if !sp.sync || sp.sdk_active {
                                continue;
                            }
                        }
                        let session_id = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]);
                        let sequence = u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]);

                        let key_id = u16::from_be_bytes([buf[9], buf[10]]);
                        let stream_id =
                            u32::from_be_bytes([buf[11], buf[12], buf[13], buf[14]]);

                        let opened = open_media(
                            &mut media_key.lock().unwrap_or_else(PoisonError::into_inner),
                            channel_id.load(Ordering::Relaxed),
                            VoicePacketType::Position as u8,
                            session_id,
                            stream_id,
                            key_id,
                            (sequence, 0),
                            &buf[header_size..n],
                        );
                        let plaintext = match opened {
                            Some(Ok(decrypted)) => decrypted,
                            Some(Err(e)) => {
                                if log_due(&mut decrypt_log) {
                                    warn!("position decryption failed from session {session_id}: {e}");
                                }
                                continue;
                            }
                            None => continue,
                        };
                        let Ok(payload) = PositionPayload::from_bytes(&plaintext) else {
                            continue;
                        };

                        // While we are not syncing, our own layout of the room
                        // is authoritative and peers' positions are ignored.
                        let accepted = {
                            let mut sp = match spatial.lock() {
                                Ok(s) => s,
                                Err(poisoned) => poisoned.into_inner(),
                            };
                            if sp.sync && !sp.sdk_active {
                                let src = sp
                                    .sources
                                    .entry(session_id)
                                    .or_insert_with(l4f_audio::spatial::Source::default);
                                src.pos = [payload.x, payload.y, payload.z];
                                true
                            } else {
                                false
                            }
                        };
                        if accepted {
                            emit_server(
                                &app_handle,
                                &server,
                                "user-position",
                                serde_json::json!({
                                    "user_id": session_id,
                                    "x": payload.x,
                                    "y": payload.y,
                                    "z": payload.z,
                                }),
                            );
                        }
                    }
                    // Voice: EndOfTransmission
                    0x02 => {
                        if n < voipc_protocol::voice::VOICE_HEADER_SIZE {
                            continue;
                        }
                        let session_id =
                            u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]);
                        // Where the talker's next phrase starts (0 from a 1.14
                        // desktop sender: not said)
                        let next_sequence =
                            u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]);
                        // To the mixer, in order with the voice. The lane
                        // resets the jitter buffer after draining the buffered
                        // tail (an immediate reset would clip the end of the
                        // last word); the decoder stays alive for continuity
                        // across bursts. A repeated or stale copy is not news:
                        // the lane ignores it, and so does the speaking
                        // indicator, which only one the lane took turns off
                        // (`eot_taken`, below)
                        if !mix_in.send(Inbound::Eot {
                            key: session_id,
                            next: next_sequence,
                        }) && log_due(&mut source_log)
                        {
                            warn!("the voice mixer is not taking packets, dropping an end of transmission");
                        }
                    }
                    // Screen share audio (encrypted only)
                    0x15 => {
                        if n < SCREEN_AUDIO_HEADER_SIZE {
                            continue;
                        }
                        let packet = match ScreenShareAudioPacket::from_bytes(buf) {
                            Ok(p) => p,
                            Err(_) => continue,
                        };

                        // Decrypt encrypted screen audio
                        if !packet.encrypted {
                            continue;
                        }
                        let opened = open_media(
                            &mut media_key.lock().unwrap_or_else(PoisonError::into_inner),
                            channel_id.load(Ordering::Relaxed),
                            0x15,
                            packet.session_id,
                            packet.stream_id,
                            packet.key_id,
                            (packet.sequence, 0),
                            &packet.opus_data,
                        );
                        let opus_data = match opened {
                            Some(Ok(decrypted)) => decrypted,
                            Some(Err(e)) => {
                                if log_due(&mut decrypt_log) {
                                    warn!("Screen audio decryption failed: {}", e);
                                }
                                continue;
                            }
                            None => {
                                if log_due(&mut key_log) {
                                    warn!("Received encrypted screen audio but no media key");
                                }
                                continue;
                            }
                        };

                        // Feed the mixer like a voice stream (flagged key) —
                        // screen audio gains jitter/reorder protection and is
                        // mixed correctly with simultaneous voice.
                        if !mix_in.send(Inbound::Screen {
                            key: packet.session_id | SCREEN_AUDIO_FLAG,
                            sequence: packet.sequence,
                            opus: opus_data,
                        }) {
                            if log_due(&mut source_log) {
                                warn!("the voice mixer is not taking packets, dropping screen audio");
                            }
                            continue;
                        }
                        screen_audio_recv_count.fetch_add(1, Ordering::Relaxed);
                    }
                    // The pong to our keepalive ping (latency_task)
                    0x04 => {
                        if let Ok(pong) = VoicePacket::from_bytes(buf) {
                            let rtt = (screenshare::epoch_ms() as u32).wrapping_sub(pong.sequence);
                            // A wrapped or stale sequence would read as minutes
                            if rtt < 60_000 {
                                emit_server(
                                    &app_handle,
                                    &server,
                                    "latency-update",
                                    serde_json::json!({"ms": rtt, "tcp": tunnel}),
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
            // An end of transmission the talker's lane took (handed to the
            // mixer above, decided there in order with the voice)
            Some(session_id) = eot_taken.recv() => {
                last_voice_time.remove(&session_id);
                emit_server(
                    &app_handle,
                    &server,
                    "user-speaking",
                    serde_json::json!({"user_id": session_id, "speaking": false}),
                );
                if in_voice() {
                    app_handle.state::<AppState>().sdk_event(SdkEvent::Talk {
                        user_id: session_id,
                        speaking: false,
                    });
                }
            }
            // Periodically check for users who stopped sending voice (VAD mode timeout)
            _ = speaking_timeout.tick() => {
                let now = std::time::Instant::now();
                let expired: Vec<u32> = last_voice_time.iter()
                    .filter(|(_, t)| now.duration_since(**t).as_millis() > SPEAKING_TIMEOUT_MS)
                    .map(|(id, _)| *id)
                    .collect();
                for user_id in expired {
                    last_voice_time.remove(&user_id);
                    emit_server(
                        &app_handle,
                        &server,
                        "user-speaking",
                        serde_json::json!({"user_id": user_id, "speaking": false}),
                    );
                    if in_voice() {
                        app_handle
                            .state::<AppState>()
                            .sdk_event(SdkEvent::Talk { user_id, speaking: false });
                    }
                }
            }
        }
    }
}

/// Viewer loss reports to the sharer cover this window.
const LOSS_REPORT_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);

/// Server → client video: the packets of every frame in arrival order
/// (`VideoIn`: QUIC's per-frame streams or the tunnel's messages), fed to the
/// assembler as they arrive.
/// Decrypts, reassembles, hands complete frames to the decode task, requests a
/// keyframe on loss and keeps asking while there is nothing clean to show, and
/// reports the loss to the sharer every 2 s so it can lower its bitrate/fps.
///
/// `edge`: the watched share's records when they come from a media edge, put through
/// the same assembler. Each whole frame of the watched share stamps
/// `last_good_frame_ms`, the edge task's watchdog: every fragment of it decrypted, so
/// an edge that forwards garbage or partial frames never stamps it.
#[allow(clippy::too_many_arguments)]
async fn video_stream_receiver_task(
    mut input: VideoIn,
    mut edge: edge_view::EdgeIn<Vec<Vec<u8>>>,
    last_good_frame_ms: Arc<AtomicU64>,
    video_decode_tx: mpsc::Sender<(Vec<u8>, bool, bool)>,
    media_key: Arc<std::sync::Mutex<MediaKeyRing>>,
    channel_id: Arc<AtomicU32>,
    screen_video_frames_received: Arc<AtomicU32>,
    screen_video_frames_dropped: Arc<AtomicU32>,
    screen_video_bytes_received: Arc<AtomicU64>,
    tcp_tx: ControlTx,
    watching_user_id: Arc<AtomicU32>,
    needs_keyframe: Arc<AtomicBool>,
) {
    let mut video_assembler = FrameAssembler::new();
    let mut current_video_session: Option<u32> = None;
    let (mut key_log, mut decrypt_log, mut budget_log) = (None, None, None);
    let mut last_keyframe_request = std::time::Instant::now() - std::time::Duration::from_secs(10);
    // A frame went missing since the last one handed to the decode task
    let mut gap = false;
    let mut window_started = std::time::Instant::now();
    let mut window_dropped: u32 = 0;
    let mut window_received: u32 = 0;
    let mut budget = FrameBudget::new(std::time::Instant::now());
    // The frame being put together and when its first fragment came (`share view:`)
    let mut first_fragment: Option<(u32, std::time::Instant)> = None;
    // At most once a second, which is also all the server relays: a request
    // that went unanswered (rate-limited, or its keyframe lost) is made again.
    let request_keyframe = |last: &mut std::time::Instant| {
        let sharer_id = watching_user_id.load(Ordering::Relaxed);
        if sharer_id == 0 || last.elapsed() < std::time::Duration::from_secs(1) {
            return;
        }
        let msg = ClientMessage::RequestKeyframe {
            sharer_user_id: sharer_id,
        };
        if tcp_tx.send(&msg).is_ok() {
            info!("requested a keyframe from sharer {}", sharer_id);
        }
        *last = std::time::Instant::now();
    };

    while let Some(records) = edge_view::merged(input.next(), &mut edge).await {
        for packet_bytes in records {
            let n = packet_bytes.len();
            if n < VIDEO_HEADER_SIZE {
                continue;
            }
            let packet_type = packet_bytes[0];
            if packet_type != 0x13 && packet_type != 0x14 {
                continue;
            }
            let mut packet = match VideoPacket::from_bytes(&packet_bytes) {
                Ok(p) => p,
                Err(_) => continue,
            };

            screen_video_bytes_received.fetch_add(n as u64, Ordering::Relaxed);

            // Decrypt (plaintext video is never relayed)
            let opened = open_media(
                &mut media_key.lock().unwrap_or_else(PoisonError::into_inner),
                channel_id.load(Ordering::Relaxed),
                packet_type,
                packet.session_id,
                packet.stream_id,
                packet.key_id,
                (packet.frame_id, packet.fragment_index as u32),
                &packet.payload,
            );
            match opened {
                Some(Ok(decrypted)) => packet.payload = decrypted,
                Some(Err(e)) => {
                    if log_due(&mut decrypt_log) {
                        warn!("Video decryption failed: {}", e);
                    }
                    continue;
                }
                None => {
                    if log_due(&mut key_log) {
                        warn!("Received encrypted video but no media key");
                    }
                    continue;
                }
            }

            // Detect sharer change — reset assembler (the old
            // sharer's audio source just goes idle and is pruned)
            if current_video_session != Some(packet.session_id) {
                video_assembler.reset();
                current_video_session = Some(packet.session_id);
            }

            if first_fragment.is_none_or(|(id, _)| id != packet.frame_id) {
                first_fragment = Some((packet.frame_id, std::time::Instant::now()));
            }
            let result = video_assembler.add_fragment(&packet);

            // A frame was lost: the next one handed on carries the gap, and
            // the decode task suppresses rendering from there
            if result.frame_dropped {
                screen_video_frames_dropped.fetch_add(1, Ordering::Relaxed);
                window_dropped += 1;
                gap = true;
                request_keyframe(&mut last_keyframe_request);
            }

            if let Some((frame_data, is_keyframe)) = result.frame {
                if packet.session_id == watching_user_id.load(Ordering::Relaxed) {
                    last_good_frame_ms.store(edge_view::now_ms(), Ordering::Relaxed);
                }
                screen_video_frames_received.fetch_add(1, Ordering::Relaxed);
                window_received += 1;
                if let Some((_, at)) = first_fragment.take() {
                    crate::view_timing::assembled(at.elapsed());
                }
                // Past what any share sends: lost like on the wire (S-045)
                if !budget.take(std::time::Instant::now()) {
                    gap = true;
                    screen_video_frames_dropped.fetch_add(1, Ordering::Relaxed);
                    window_dropped += 1;
                    if log_due(&mut budget_log) {
                        warn!("screen share sends more frames than any share does — dropping some");
                    }
                    request_keyframe(&mut last_keyframe_request);
                    continue;
                }
                // To the WebView when it decodes this share, else to the decode task
                match crate::view_queue::push(frame_data, is_keyframe, gap) {
                    crate::view_queue::Pushed::Queued => gap = false,
                    crate::view_queue::Pushed::TooLarge => {
                        gap = true;
                        screen_video_frames_dropped.fetch_add(1, Ordering::Relaxed);
                        if log_due(&mut budget_log) {
                            warn!("a share keyframe is larger than any viewer shows — dropped");
                        }
                    }
                    // Send to decode task — drop if full to avoid stalling voice.
                    // Lost here is lost like on the wire.
                    crate::view_queue::Pushed::Native(frame_data) => {
                        match video_decode_tx.try_send((frame_data, is_keyframe, gap)) {
                            Ok(()) => gap = false,
                            Err(_) => {
                                gap = true;
                                screen_video_frames_dropped.fetch_add(1, Ordering::Relaxed);
                                window_dropped += 1;
                                warn!("video decode channel full — dropping assembled frame");
                                request_keyframe(&mut last_keyframe_request);
                            }
                        }
                    }
                }
            }

            // Keep asking while there is nothing clean to show: the server
            // rate-limits keyframe relays, so the one a join or a loss
            // triggered may never have come.
            // (A WebView that decodes the share says so in its pulls; the decode task's flag
            // is not its.)
            let wants = if crate::view_queue::active() {
                crate::view_queue::wants_key()
            } else {
                needs_keyframe.load(Ordering::Acquire)
            };
            if wants || !video_assembler.has_keyframe() {
                request_keyframe(&mut last_keyframe_request);
            }
        }

        // Loss report: tell the sharer what this window lost so it can adapt
        if window_started.elapsed() >= LOSS_REPORT_WINDOW {
            let sharer_id = watching_user_id.load(Ordering::Relaxed);
            if window_dropped > 0 && sharer_id != 0 {
                let msg = ClientMessage::VideoLossReport {
                    sharer_user_id: sharer_id,
                    frames_dropped: window_dropped,
                    frames_received: window_received,
                };
                let _ = tcp_tx.send(&msg);
                info!(
                    dropped = window_dropped,
                    received = window_received,
                    "reported frame loss to the sharer"
                );
            }
            window_started = std::time::Instant::now();
            window_dropped = 0;
            window_received = 0;
        }
    }
}

/// The most frames decoded between two renders (about 130 ms at 60 fps).
const MAX_DECODE_BATCH: usize = 8;

/// The most frames a viewer hands its decoder in a second, on average and in
/// one burst: past any share's 60 fps. A sharer that sends more (tiny frames,
/// thousands a second) makes the viewer drop the rest and ask for a
/// keyframe, never decode without end (S-045).
const MAX_VIEW_FPS: f64 = 90.0;

/// A token bucket of `MAX_VIEW_FPS` over the frames handed to the decoder.
struct FrameBudget {
    tokens: f64,
    at: std::time::Instant,
}

impl FrameBudget {
    fn new(now: std::time::Instant) -> Self {
        FrameBudget {
            tokens: MAX_VIEW_FPS,
            at: now,
        }
    }

    /// Whether one more frame may be decoded at `now`.
    fn take(&mut self, now: std::time::Instant) -> bool {
        let since = now.saturating_duration_since(self.at).as_secs_f64();
        self.tokens = (self.tokens + since * MAX_VIEW_FPS).min(MAX_VIEW_FPS);
        self.at = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Video decode + render task: runs on a blocking thread to avoid stalling
/// the media receivers. Decodes ALL frames to maintain codec state, but only
/// JPEG-encodes and emits the most recent frame (frame skipping).
///
/// **Render suppression:** When loss breaks the decoder's reference chain, all
/// subsequent delta frames decode to gray/corrupted pixels. Instead of displaying
/// these, we suppress rendering until a keyframe decodes and resets the decoder
/// state. Judged frame by frame in arrival order (`chain_intact`), so a keyframe
/// queued before a loss does not vouch for the frames after it. While suppressed,
/// `needs_keyframe` is set and the stream receiver keeps asking for a keyframe.
/// The viewer sees the last good frame (frozen) instead of gray corruption.
fn video_decode_render_task(
    mut decode_rx: mpsc::Receiver<(Vec<u8>, bool, bool)>,
    app_handle: tauri::AppHandle,
    watching_user_id: Arc<AtomicU32>,
    watching_codec: Arc<AtomicU8>,
    screen_video_resolution: Arc<AtomicU32>,
    needs_keyframe: Arc<AtomicBool>,
    server: Arc<str>,
) {
    let mut decoder: Option<l4f_video::decoder::Decoder> = None;
    let mut buffers = match screenshare::FrameDecodeBuffers::new() {
        Ok(b) => b,
        Err(e) => {
            error!("Failed to init frame decode buffers: {e}");
            return;
        }
    };
    let mut suppress_render = false;
    // The share the current decoder belongs to (sharer, codec); a change in
    // either invalidates its reference frames.
    let mut decoder_for: Option<(u32, voipc_protocol::types::VideoCodec)> = None;
    let mut reported_missing_decoder: Option<voipc_protocol::types::VideoCodec> = None;

    while let Some(first) = decode_rx.blocking_recv() {
        // A different codec cannot be read by this decoder at all, and a
        // different sharer's deltas would decode against the previous share's
        // reference frames. Either way: start over and wait for a keyframe.
        let want_codec =
            voipc_protocol::types::VideoCodec::from_u8(watching_codec.load(Ordering::Relaxed));
        let want_sharer = watching_user_id.load(Ordering::Relaxed);
        if decoder_for.is_some_and(|had| had != (want_sharer, want_codec)) {
            info!("screen share changed (sharer {want_sharer}, {want_codec:?}) — rebuilding the decoder");
            decoder = None;
            suppress_render = true;
        }

        let dec = match decoder.as_mut() {
            Some(d) => d,
            None => {
                match l4f_video::decoder::Decoder::new(crate::screenshare::codec_of(want_codec)) {
                    Ok(d) => {
                        decoder_for = Some((want_sharer, want_codec));
                        reported_missing_decoder = None;
                        decoder.insert(d)
                    }
                    Err(e) => {
                        warn!("{want_codec:?} decoder creation failed: {e} — skipping frame");
                        suppress_render = true;
                        needs_keyframe.store(true, Ordering::Release);
                        // Tell the user once per codec instead of logging per frame
                        if reported_missing_decoder != Some(want_codec) {
                            reported_missing_decoder = Some(want_codec);
                            emit_server(
                                &app_handle,
                                &server,
                                "screenshare-error",
                                serde_json::json!({
                                    "reason": format!(
                                        "This device cannot decode the {want_codec:?} video this share uses"
                                    )
                                }),
                            );
                        }
                        continue;
                    }
                }
            }
        };

        // ALWAYS decode — maintains codec reference state even when render is suppressed.
        // Skipping decode would cause even more corruption when rendering resumes.
        // Everything queued is decoded in order, but only the latest result is
        // kept for rendering.
        let mut latest_decoded = Vec::new();
        let mut next = Some(first);
        let mut batch = 0;
        while let Some((frame_data, is_keyframe, gap_before)) = next {
            batch += 1;
            let started = std::time::Instant::now();
            let decoded = dec.decode(&frame_data);
            #[cfg(target_os = "android")]
            let copy = Some(dec.take_copy_time());
            #[cfg(not(target_os = "android"))]
            let copy = None;
            crate::view_timing::decoded(started.elapsed(), copy);
            if let Err(e) = &decoded {
                warn!("{want_codec:?} decode error: {}", e);
            }
            let intact = chain_intact(!suppress_render, gap_before, is_keyframe, decoded.is_ok());
            if intact && suppress_render {
                info!("render resumed after keyframe");
            }
            suppress_render = !intact;
            if let Ok(d) = decoded {
                latest_decoded = d;
            }
            // Show a picture every few frames even when the stream outruns
            // the decoder: draining "everything queued" never ends then, and
            // the viewer stays on "Waiting for video stream" for good
            next = if batch < MAX_DECODE_BATCH {
                decode_rx.try_recv().ok()
            } else {
                None
            };
        }
        needs_keyframe.store(suppress_render, Ordering::Release);

        // JPEG-encode and emit only if not suppressed
        if !suppress_render {
            for df in &mut latest_decoded {
                let packed = (df.width << 16) | df.height;
                screen_video_resolution.store(packed, Ordering::Relaxed);
                screenshare::render_frame(df, &app_handle, &mut buffers);
            }
        }
    }
    info!("video decode+render task ended");
}

/// Whether the decoder's reference chain is intact after one more frame: a
/// keyframe that decoded mends it; a gap in front of a frame, or a frame that
/// failed to decode, breaks it.
fn chain_intact(intact: bool, gap_before: bool, is_keyframe: bool, decoded: bool) -> bool {
    decoded && (is_keyframe || (intact && !gap_before))
}

/// What a failed microphone start says (D1-05): the system's words, except
/// where the system refuses access, which says where to allow it. Windows
/// words E_ACCESSDENIED in the user's language, so its code is what counts.
pub(crate) fn mic_error_text(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    let denied = raw.contains("0x80070005")
        || lower.contains("access is denied")
        || lower.contains("permission denied");
    if !denied {
        raw.to_string()
    } else if cfg!(windows) {
        "Windows is blocking the microphone: Settings → Privacy & security → Microphone, \
         and let desktop apps use it"
            .into()
    } else if cfg!(target_os = "android") {
        "Android is blocking the microphone: allow VoIPC to use it in its app permissions".into()
    } else {
        format!("The system is blocking the microphone: {raw}")
    }
}

/// Whether a capture said `media-key-missing` and no frame has had a key since. Process-wide,
/// as the warning is (one toast): a push-to-talk press that said it can end before the key
/// comes, and the next press with a key takes it back. The keys' arrival says it too: the
/// handover's on the old path, `gk_net::install_voice` under the group key; a second one is a
/// no-op.
static KEY_WAIT_SAID: AtomicBool = AtomicBool::new(false);

/// Whether this frame has news for the UI about the room's key: without one, that frames have
/// waited 2 s for it (`media-key-missing`, once a wait); with one, that the wait is over
/// (`media-key-installed`), once a capture said it, this one or an earlier one (`said`).
fn key_news(
    have_key: bool,
    since: &mut Option<std::time::Instant>,
    emitted: &mut bool,
    said: &AtomicBool,
    now: std::time::Instant,
) -> bool {
    if have_key {
        *since = None;
        *emitted = false;
        return said.load(Ordering::Relaxed) && said.swap(false, Ordering::Relaxed);
    }
    let since = *since.get_or_insert(now);
    if *emitted || now.duration_since(since) <= std::time::Duration::from_secs(2) {
        return false;
    }
    *emitted = true;
    said.store(true, Ordering::Relaxed);
    true
}

/// What the capture chain reads from the app per frame, each at the point the
/// loop always read it (the user may change them live).
struct MicSettings<'a> {
    noise_suppression: &'a AtomicBool,
    vad_threshold_db: &'a AtomicI32,
    sender_lane: &'a AtomicU32,
    current_audio_level: &'a AtomicI32,
    input_gain: &'a AtomicU32,
}

impl l4f_audio::voice_send::MicControls for MicSettings<'_> {
    fn noise_suppression(&self) -> bool {
        self.noise_suppression.load(Ordering::Relaxed)
    }

    fn vad_threshold_db(&self) -> f32 {
        self.vad_threshold_db.load(Ordering::Relaxed) as f32
    }

    fn sender_lane(&self) -> u32 {
        self.sender_lane.load(Ordering::Relaxed)
    }

    /// The input gain is the chain's, behind the echo canceller and ramped
    /// (1.15 T2.6); the capture callback runs at unity
    fn input_gain(&self) -> f32 {
        f32::from_bits(self.input_gain.load(Ordering::Relaxed))
    }

    /// The meter, for the UI (×100 for fixed-point precision)
    fn level(&mut self, db: f32) {
        self.current_audio_level
            .store((db * 100.0) as i32, Ordering::Relaxed);
    }
}

/// Copies of every end of transmission, and the gap between them. One copy
/// is a single point of loss (B3-F4): a lost end costs every listener 60 ms
/// of concealment and a re-buffer. Spaced, because a loss burst or a shared
/// UDP datagram would take back-to-back copies together.
const EOT_COPIES: u32 = 3;
const EOT_REPEAT_GAP: std::time::Duration = std::time::Duration::from_millis(20);

/// The end of a phrase as every receiver reads it: an EndOfTransmission that
/// carries the sequence the next phrase starts at (`voice_sequence` now), so
/// a receiver can tell a late copy from a current one (1.14 receivers read
/// no sequence; a copy only sets the flag the first one set).
///
/// Returns the first copy for the caller to send its own way, behind the
/// last voice frame. The other copies follow `EOT_REPEAT_GAP` apart from a
/// runtime task, each skipped once the counter moved: a new phrase started
/// and its voice must not be followed by an old end. Nothing in it comes
/// from the audio: the sequence is the counter every voice header carries,
/// and the size is the fixed 9-byte header.
pub(crate) fn end_of_transmission(
    session_id: u32,
    voice_sequence: &Arc<AtomicU32>,
    voice_tx: &mpsc::Sender<Vec<u8>>,
) -> Vec<u8> {
    let next = voice_sequence.load(Ordering::Relaxed);
    let packet = VoicePacket::end_of_transmission(session_id, next).to_bytes();
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        let (sequence, tx, copy) = (voice_sequence.clone(), voice_tx.clone(), packet.clone());
        runtime.spawn(async move {
            for _ in 1..EOT_COPIES {
                tokio::time::sleep(EOT_REPEAT_GAP).await;
                if sequence.load(Ordering::Relaxed) != next || tx.send(copy.clone()).await.is_err()
                {
                    break;
                }
            }
        });
    }
    packet
}

use l4f_audio::voice_send::SendMode;

/// The push-to-talk key, as every capture task reads it (one microphone at a
/// time, on the voice connection). The user's key and a game's hold both
/// count: commands.rs sets it once either holds and clears it once neither
/// does.
pub(crate) static PTT_KEYS: l4f_audio::voice_send::KeyLog = l4f_audio::voice_send::KeyLog::new();

/// Bumped when the user picks another microphone: a running capture task
/// moves to it (desktop; the call goes on, only the stream is rebuilt).
pub(crate) static INPUT_DEVICE_CHANGES: AtomicU32 = AtomicU32::new(0);

/// Push-to-talk keeps the microphone open between presses and sends by
/// capture time (desktop, which has the device's capture timestamps).
/// Android keeps 1.14's rule: the capture runs only while the key is down.
pub(crate) const WARM_PTT: bool = cfg!(not(target_os = "android"));

/// What opened a capture task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MicOpener {
    /// A press: the user's key, a game's hold, voice activation's hold.
    Press,
    /// Push-to-talk's microphone for the call (commands.rs
    /// `settle_ptt_mic`): the seat, unmute, undeafen, the mode, the mic
    /// test's end. No key went down for it.
    Call,
}

/// Whether a capture task's push-to-talk gate starts pressed, so that it
/// sends from the stream's first sample: only when a press opened it and the
/// key is still down. A microphone opened for the call may find the key
/// "down" for a press nothing will release (one whose own start failed: the
/// UI showed no "Talking" for it, so it sends no release), and would then go
/// on air with no key down (w3-warm review F1); there a key already down
/// needs a new press.
fn gate_starts_held(opener: MicOpener, key_down: bool) -> bool {
    opener == MicOpener::Press && key_down
}

/// A capture stream as the task holds it: the device, its ring and, on
/// desktop, when each of its samples was captured.
type MicStream = (
    l4f_audio::capture::CaptureStream,
    ringbuf::HeapCons<f32>,
    Option<l4f_audio::voice_send::StampReader>,
);

fn open_mic(
    device_name: Option<&str>,
    error: &Arc<AtomicBool>,
    gain: &Arc<AtomicU32>,
) -> anyhow::Result<MicStream> {
    #[cfg(not(target_os = "android"))]
    {
        let (stream, ring, stamps) =
            l4f_audio::capture::start_capture_timed(device_name, error.clone(), gain.clone())?;
        Ok((stream, ring, Some(stamps)))
    }
    #[cfg(target_os = "android")]
    {
        let (stream, ring) =
            l4f_audio::capture::start_capture(device_name, error.clone(), gain.clone())?;
        Ok((stream, ring, None))
    }
}

/// A dead capture stream is rebuilt at once the first time, and then no more
/// than once a second (op F4: a stream Android disconnected right after it
/// started, which every call-mode change does, waited out the rest of that
/// second before).
fn rebuild_due(last: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    last.is_none_or(|t| now.duration_since(t) >= std::time::Duration::from_secs(1))
}

/// Capture+encode task: reads from mic, encodes to Opus, encrypts with
/// AES-256-GCM if a media key is available, then sends as datagrams.
/// Runs on a blocking thread since it polls the ring buffer. `opened` hears
/// whether the microphone opened: a start that failed is the caller's error,
/// so nothing claims "Talking" over a closed microphone (D1-05).
///
/// Push-to-talk on desktop: the task lives for the call (commands.rs opens
/// it when voice is joined and closes it on mute, deafen and leave), and its
/// [`l4f_audio::voice_send::PttGate`] lets out only what was captured
/// while the key was down; after a release it sends the audio captured
/// before it, then the end of the transmission, by itself.
#[allow(unused_assignments)] // capture_stream is a hold-to-keep-alive handle
#[allow(clippy::too_many_arguments)]
pub fn spawn_capture_encode_task(
    device_name: Option<String>,
    session_id: u32,
    transmitting: Arc<AtomicBool>,
    voice_tx: mpsc::Sender<Vec<u8>>,
    media_key: Arc<std::sync::Mutex<MediaKeyRing>>,
    channel_id: Arc<AtomicU32>,
    voice_mode: Arc<AtomicU8>,
    vad_threshold_db: Arc<AtomicI32>,
    current_audio_level: Arc<AtomicI32>,
    noise_suppression: Arc<AtomicBool>,
    is_muted: Arc<AtomicBool>,
    voice_sequence: Arc<AtomicU32>,
    sender_lane: Arc<AtomicU32>,
    input_gain: Arc<AtomicU32>,
    app_handle: tauri::AppHandle,
    server: Arc<str>,
    opener: MicOpener,
    opened: tokio::sync::oneshot::Sender<Result<(), String>>,
) -> tokio::task::JoinHandle<()> {
    tokio::task::spawn_blocking(move || {
        let mut device_name = device_name;
        // Whether voice was going out on the previous frame (talk edges)
        let mut was_on_air = false;
        let capture_error = Arc::new(AtomicBool::new(false));
        // The microphone this task opened (a change moves it, below)
        let mut device_change = INPUT_DEVICE_CHANGES.load(Ordering::Relaxed);
        // Whether the key is down as the stream opens: what it captures is
        // then all after the press. Only a press's own start trusts that
        // (`gate_starts_held`)
        // The key log's ticket: a newer capture task ends this one at its next
        // frame (it outlived its stop), so the two never split the key's edges
        let (held, key_ticket) = PTT_KEYS.begin_reader();
        let mut gate = l4f_audio::voice_send::PttGate::new(gate_starts_held(opener, held));
        let mut edges = Vec::new();
        // The capture callback runs at unity: the input gain is the chain's,
        // behind the echo canceller (1.15 T2.6)
        let unity_gain = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let started = open_mic(device_name.as_deref(), &capture_error, &unity_gain)
            .map_err(|e| {
                error!("Failed to start audio capture: {}", e);
                mic_error_text(&e.to_string())
            })
            .and_then(|capture| {
                let encoder = l4f_audio::encoder::Encoder::new().map_err(|e| {
                    error!("Failed to create Opus encoder: {}", e);
                    format!("could not start the voice encoder: {e}")
                })?;
                Ok((capture, encoder))
            });
        let ((mut _capture_stream, mut consumer, mut stamps), encoder) = match started {
            Ok(started) => {
                let _ = opened.send(Ok(()));
                started
            }
            // Not retried here: the next press (or voice activation) asks
            // again. Said as an error with nothing on its way.
            Err(why) => {
                transmitting.store(false, Ordering::Relaxed);
                let _ = app_handle.emit(
                    "audio-device-error",
                    serde_json::json!({ "error": why, "retrying": false }),
                );
                let _ = opened.send(Err(why));
                return;
            }
        };

        // The burst-protection step this connection's policy picks (1.15.0): read
        // by the encoder each frame
        let encoder = match app_handle
            .state::<AppState>()
            .connections
            .blocking_read()
            .get(&*server)
        {
            Some(c) => encoder.following(c.voice_quality.protection.clone()),
            None => encoder,
        };
        // Whole 20 ms frames out of the capture ring (960 samples)
        let mut frame = l4f_audio::voice_send::FrameAssembler::new(encoder.frame_size());
        let mut pre_roll = l4f_audio::voice_send::PreRoll::new(encoder.frame_size());
        // The echo canceller's reference: what the mixer plays from now on
        #[cfg(not(target_os = "android"))]
        let echo_reference = {
            let reference = app_handle.state::<AppState>().echo_reference.clone();
            reference.clear();
            reference
        };
        let mut stream_dead = false;
        // The last rebuild attempt: none yet, so the first is at once
        let mut last_rebuild: Option<std::time::Instant> = None;
        // The next frame's first sample, counted from the stream's start
        let mut frame_index: u64 = 0;
        // Whether the UI was told the microphone is gone
        let mut capture_error_said = false;
        // "Waiting for media key" UI warning, emitted once per gap
        let mut key_missing_since: Option<std::time::Instant> = None;
        let mut key_missing_emitted = false;

        // The per-frame chain (l4f-audio, shared with the voice bench): the
        // echo canceller (desktop), RNNoise, the voice detector, our own
        // lane, the limiter and the encoder. The send gate stays here.
        let chain = l4f_audio::voice_send::CaptureChain::new(
            encoder,
            vad_threshold_db.load(Ordering::Relaxed) as f32,
        );
        #[cfg(not(target_os = "android"))]
        let chain = chain.with_echo(echo_reference);
        let mut chain = chain;
        // What the chain reads from the app per frame
        let mut controls = MicSettings {
            noise_suppression: &noise_suppression,
            vad_threshold_db: &vad_threshold_db,
            sender_lane: &sender_lane,
            current_audio_level: &current_audio_level,
            input_gain: &input_gain,
        };

        info!("capture+encode task started");

        'capture: while transmitting.load(Ordering::Relaxed) {
            // The user picked another microphone: the call stays, the stream
            // moves to it (op F10; it used to wait for the next rejoin)
            let changes = INPUT_DEVICE_CHANGES.load(Ordering::Relaxed);
            if changes != device_change {
                device_change = changes;
                let chosen = app_handle.state::<AppState>().config().input_device.clone();
                if chosen != device_name {
                    info!("microphone changed — moving the capture to it");
                    device_name = chosen;
                    if !stream_dead {
                        capture_error.store(true, Ordering::Relaxed);
                    }
                    last_rebuild = None;
                }
            }
            // Rebuild the capture stream if the device died (unplug etc.)
            // Said only when the reopen fails, as for playback: Android
            // disconnects the stream on every route change, the call's own
            // mode switch included, and a reopen a moment later is no news.
            if capture_error.swap(false, Ordering::Relaxed) && !stream_dead {
                stream_dead = true;
                warn!("capture device error — attempting recovery");
                // The reopen keeps to the chosen device, so this can last until
                // it is plugged back in (dive 6 F8): the phrase ends now, for
                // the room and for a mod, as a release ends it
                if std::mem::take(&mut was_on_air) {
                    let eot = end_of_transmission(session_id, &voice_sequence, &voice_tx);
                    let _ = voice_tx.blocking_send(eot);
                    app_handle.state::<AppState>().sdk_event(SdkEvent::Talk {
                        user_id: session_id,
                        speaking: false,
                    });
                }
            }
            if stream_dead {
                let now = std::time::Instant::now();
                if rebuild_due(last_rebuild, now) {
                    last_rebuild = Some(now);
                    match open_mic(device_name.as_deref(), &capture_error, &unity_gain) {
                        Ok((stream, cons, times)) => {
                            _capture_stream = stream;
                            consumer = cons;
                            stamps = times;
                            stream_dead = false;
                            frame.clear();
                            // Its samples count from 0; a key held across the
                            // rebuild opens at its first one
                            frame_index = 0;
                            gate.restart();
                            // The reference kept coming while the microphone
                            // was gone: up to half a second the canceller
                            // would read after its echo (FA-2 F4)
                            chain.restart_echo();
                            info!("capture stream restored");
                            if std::mem::take(&mut capture_error_said) {
                                let _ = app_handle.emit("audio-device-restored", ());
                            }
                        }
                        Err(e) => {
                            warn!("capture restart failed (retrying): {}", e);
                            if !std::mem::replace(&mut capture_error_said, true) {
                                let _ = app_handle.emit(
                                    "audio-device-error",
                                    serde_json::json!({
                                        "error": mic_error_text(&e.to_string()),
                                        "retrying": true,
                                    }),
                                );
                            }
                        }
                    }
                }
                if stream_dead {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                }
            }

            // Read into the remaining portion of the frame
            if !frame.fill(&mut consumer) {
                // Not enough samples yet — wait ~5ms for more audio data
                std::thread::sleep(l4f_audio::voice_send::CAPTURE_POLL);
                continue;
            }
            let pcm_buf = frame.frame_mut();
            let frame_start = frame_index;
            frame_index += pcm_buf.len() as u64;

            // The key's edges, read after the frame's samples: an edge not
            // here yet came in after all of them were captured
            edges.clear();
            if !PTT_KEYS.take_for(key_ticket, &mut edges) {
                // A newer capture task started while this one was still alive
                // (stuck opening the device or sending past its stop's 2 s
                // wait): that one has the key now, and this one sends nothing
                // more (1.15.0 warm push-to-talk review F2)
                warn!("an older capture task outlived its stop — ending it");
                break;
            }
            for &e in &edges {
                gate.edge(e);
            }
            let mode =
                match crate::app_state::VoiceMode::from_u8(voice_mode.load(Ordering::Relaxed)) {
                    crate::app_state::VoiceMode::Ptt => SendMode::PushToTalk,
                    crate::app_state::VoiceMode::Vad => SendMode::VoiceActivation,
                    crate::app_state::VoiceMode::AlwaysOn => SendMode::AlwaysOn,
                };

            // The echo out, noise suppression, the voice detector and the
            // meter, then our own lane (on every frame, on air or not).
            // Push-to-talk on desktop gates it by capture time on the way
            let timed = stamps.is_some();
            let mic = match stamps.as_mut() {
                Some(stamps) if mode == SendMode::PushToTalk => {
                    chain.process_gated(pcm_buf, &mut controls, &mut gate, stamps, frame_start)
                }
                other => {
                    // Kept current for a switch to push-to-talk: the stamps
                    // drained, the gate holding no press from another mode
                    if let Some(stamps) = other {
                        stamps.update();
                    }
                    gate = l4f_audio::voice_send::PttGate::new(false);
                    let mut mic = chain.process(pcm_buf, &mut controls);
                    // Without capture times (Android) this task runs only
                    // while the key is down: its existence is the gate
                    mic.pressed = !timed;
                    mic
                }
            };
            let fx = mic.fx;

            // Voice actually on the wire, which is what a mod means by
            // "speaking": `transmitting` is always true in VAD and always-on
            // mode, so only this gate knows. Published on the edges.
            let muted = is_muted.load(Ordering::Relaxed);
            let on_air = l4f_audio::voice_send::on_air(mode, &mic, muted);
            // The voice gate's pre-roll (voice-activated mode only; a muted
            // frame, any other mode or a squelch effect forgets it): the
            // frames from just before the gate opened go out first, in order
            // (1.15 T2.3)
            let kept = pre_roll.step(mode, muted, on_air, fx, pcm_buf).len();
            if on_air != was_on_air {
                was_on_air = on_air;
                if !on_air {
                    // Say the phrase ended, exactly as releasing push-to-talk
                    // does. A voice-activated sender otherwise just stops, and
                    // a pause is then indistinguishable from a network stall:
                    // every receiver conceals its way into the silence before
                    // its jitter buffer re-arms, and a radio's squelch waits
                    // out the full idle timeout instead of closing on the end.
                    let eot = end_of_transmission(session_id, &voice_sequence, &voice_tx);
                    let _ = voice_tx.blocking_send(eot);
                }
                // Not gated on voice like the receive side: a capture only
                // ever starts on the voice connection, and its closing edge
                // has to reach the mod even when voice has just moved on.
                app_handle.state::<AppState>().sdk_event(SdkEvent::Talk {
                    user_id: session_id,
                    speaking: on_air,
                });
            }

            if !on_air {
                // Close the transmission so the next one opens its squelch
                // again (nothing is encoded, nothing is sent)
                chain.hold(fx);
                frame.clear();
                continue;
            }

            // The pre-roll's frames first (none but at a voice gate's
            // opening), then this one
            for k in 0..=kept {
                let pcm: &mut [f32] = if k < kept {
                    &mut pre_roll.burst(kept)[k]
                } else {
                    &mut *pcm_buf
                };
                // We have a full frame — encode and send.
                // The sequence counter lives on the connection so it never
                // restarts within a session: a restart would reuse AES-GCM
                // nonces under the channel key and desync receivers' jitter
                // buffers when the EndOfTransmission packet is lost.
                // The input gain is not clamped any more (it would square the
                // peaks before RNNoise, H3-09): the limit is here, last
                chain.limit(pcm);
                let sequence = voice_sequence.fetch_add(1, Ordering::Relaxed);
                match chain.encode(pcm) {
                    Ok(opus_data) => {
                        let packet = {
                            let key_guard =
                                media_key.lock().unwrap_or_else(PoisonError::into_inner);
                            let stream_id = key_guard.stream_id();
                            let news = key_news(
                                key_guard.current().is_some(),
                                &mut key_missing_since,
                                &mut key_missing_emitted,
                                &KEY_WAIT_SAID,
                                std::time::Instant::now(),
                            );
                            if let Some(key) = key_guard.current() {
                                let ch_id = channel_id.load(Ordering::Relaxed);
                                if news {
                                    emit_server(
                                        &app_handle,
                                        &server,
                                        "media-key-installed",
                                        serde_json::json!({"channel_id": ch_id, "key_id": key.key_id}),
                                    );
                                }
                                let aad = voipc_crypto::build_aad(ch_id, 0x05, session_id);
                                match voipc_crypto::media_encrypt(
                                    key, stream_id, sequence, 0, &aad, &opus_data,
                                ) {
                                    Ok(encrypted) => VoicePacket::encrypted_voice(
                                        session_id, sequence, key.key_id, stream_id, encrypted,
                                    ),
                                    Err(e) => {
                                        warn!("Voice encryption failed (seq {}): {}", sequence, e);
                                        // Do NOT fall back to plaintext — skip this
                                        // frame (the sequence was already consumed,
                                        // receivers treat the gap as loss).
                                        continue;
                                    }
                                }
                            } else {
                                // Never fall back to plaintext. We are waiting for
                                // the channel's media key (channel switch, or the
                                // member holding it is still establishing our
                                // Signal session); warn the UI once if it drags on.
                                if news {
                                    warn!("no media key for 2s — voice frames are being dropped");
                                    emit_server(&app_handle, &server, "media-key-missing", ());
                                }
                                continue;
                            }
                        };

                        if voice_tx.blocking_send(packet.to_bytes()).is_err() {
                            break 'capture;
                        }
                    }
                    Err(e) => {
                        warn!("Opus encode error: {}", e);
                    }
                }
            }
            frame.clear();
        }

        // PTT released (or the stream died) mid-word: a mod must not be left
        // drawing a talking icon forever.
        if was_on_air {
            app_handle.state::<AppState>().sdk_event(SdkEvent::Talk {
                user_id: session_id,
                speaking: false,
            });
        }
        info!("capture+encode task stopped");
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// T4.3 (op F4/P2): a capture stream that dies is rebuilt at once the
    /// first time, even right after it started; only repeats wait a second
    /// after the previous attempt.
    #[test]
    fn a_dead_stream_is_rebuilt_at_once_the_first_time() {
        let t = std::time::Instant::now();
        let ms = std::time::Duration::from_millis;
        assert!(rebuild_due(None, t));
        assert!(!rebuild_due(Some(t), t + ms(50)));
        assert!(!rebuild_due(Some(t), t + ms(999)));
        assert!(rebuild_due(Some(t), t + ms(1000)));
    }

    /// Mic privacy (w3-warm review F1): a microphone opened for the call
    /// sends nothing until a press it sees, even when the key log says
    /// "down" (a press whose own start failed left it so, and nothing will
    /// release it); a press's own start sends from its first sample.
    #[test]
    fn a_microphone_opened_for_the_call_waits_for_a_press() {
        use l4f_audio::voice_send::{KeyLog, PttGate};
        assert!(gate_starts_held(MicOpener::Press, true));
        assert!(!gate_starts_held(MicOpener::Press, false));
        assert!(!gate_starts_held(MicOpener::Call, true));
        assert!(!gate_starts_held(MicOpener::Call, false));

        // The failed press: its task began (taking the edge), then the open
        // failed; the key stays "down"
        let keys = KeyLog::new();
        keys.set(true);
        assert!(keys.begin());
        // The seat, an unmute, the mic test's end: the call's microphone
        let gate = PttGate::new(gate_starts_held(MicOpener::Call, keys.begin()));
        assert!(
            !gate.held() && gate.idle(),
            "nothing pressed, nothing to send"
        );
        // A press's own start
        let gate = PttGate::new(gate_starts_held(MicOpener::Press, keys.begin()));
        assert!(gate.held());
    }

    /// An end of transmission says where the next phrase starts, and its two
    /// repeats follow 20 ms apart; once a new phrase is numbered, no repeat
    /// follows its voice.
    #[tokio::test(start_paused = true)]
    async fn an_eot_carries_the_next_sequence_and_repeats_until_voice_moves_on() {
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(8);
        let sequence = Arc::new(AtomicU32::new(41));
        let first = end_of_transmission(7, &sequence, &tx);
        let eot = VoicePacket::from_bytes(&first).unwrap();
        assert_eq!(eot.packet_type, VoicePacketType::EndOfTransmission);
        assert_eq!((eot.session_id, eot.sequence), (7, 41));
        assert_eq!(first.len(), voipc_protocol::voice::VOICE_HEADER_SIZE);
        tokio::time::sleep(EOT_REPEAT_GAP * 3).await;
        assert_eq!(rx.recv().await.unwrap(), first);
        assert_eq!(rx.recv().await.unwrap(), first);
        assert!(rx.try_recv().is_err(), "three copies in all");

        // Talking again before the first repeat: no repeat at all
        let _ = end_of_transmission(7, &sequence, &tx);
        sequence.fetch_add(1, Ordering::Relaxed);
        tokio::time::sleep(EOT_REPEAT_GAP * 3).await;
        assert!(rx.try_recv().is_err());
    }

    /// The connection bars count what is heard (1.15.0): a frame FEC rebuilt
    /// is network loss but not concealed, a frame bridging a late packet is
    /// concealed but not network loss, and a screen-share lane is not the call.
    /// The first two counters keep counting every lane, as before.
    #[test]
    fn the_bars_count_voice_lanes_by_what_is_heard() {
        use l4f_audio::jitter::PopKind;
        use l4f_audio::voice_mix::LaneEvents;
        let (played, lost, q) = (
            AtomicU32::new(0),
            AtomicU32::new(0),
            VoiceQuality::default(),
        );
        let mut events = PlayedLost {
            played: &played,
            lost: &lost,
            quality: &q,
            voice: true,
        };
        events.ready();
        events.ready();
        events.lost(PopKind::LostGap, true); // rebuilt from the next packet's FEC
        events.lost(PopKind::LostGap, false); // lost, concealed
        events.lost(PopKind::StallPlc, false); // not here yet, bridged
        events.lost(PopKind::LostResync, false); // a gap too long, one frame concealed
        events.voice = false; // a screen-share lane
        events.ready();
        events.lost(PopKind::LostGap, false);
        let get = |a: &AtomicU32| a.load(Ordering::Relaxed);
        assert_eq!((get(&played), get(&lost)), (3, 5));
        assert_eq!(
            (get(&q.frames), get(&q.concealed), get(&q.network_lost)),
            (6, 3, 3)
        );
    }

    /// L-5: a quit tells every server it is going, all of them at once, and a relay that
    /// never answers holds the quit up for `QUIT_GOODBYE` and no longer.
    #[tokio::test(start_paused = true)]
    async fn a_quit_says_goodbye_to_every_server_at_once_and_never_hangs() {
        use std::time::Duration;
        let heard = Arc::new(AtomicUsize::new(0));
        let goodbyes = |relays: &[Option<u64>]| {
            let mut set = tokio::task::JoinSet::new();
            for relay in relays {
                let heard = heard.clone();
                let answers_in = *relay;
                set.spawn(async move {
                    match answers_in {
                        Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
                        None => std::future::pending::<()>().await,
                    }
                    heard.fetch_add(1, Ordering::Relaxed);
                });
            }
            set
        };
        // Two relays that answer, one after the other would take 1.2 s
        let t = tokio::time::Instant::now();
        assert!(all_within(goodbyes(&[Some(300), Some(900)]), QUIT_GOODBYE).await);
        assert_eq!(
            t.elapsed(),
            Duration::from_millis(900),
            "one after the other"
        );
        assert_eq!(heard.swap(0, Ordering::Relaxed), 2);
        // A relay that never answers beside them
        let t = tokio::time::Instant::now();
        assert!(!all_within(goodbyes(&[None, Some(300), Some(900)]), QUIT_GOODBYE).await);
        assert_eq!(t.elapsed(), QUIT_GOODBYE, "the quit waited past its bound");
        assert_eq!(
            heard.load(Ordering::Relaxed),
            2,
            "the relays that answered were cut short"
        );
        assert!(QUIT_GOODBYE <= Duration::from_millis(1500));
    }

    /// L-5 (review): what a quit does, in order, as its source says it, since its goodbyes
    /// need live connections: first the flag that keeps the goodbyes' own ends of the links
    /// from being told as lost ones (the page still lists every server, and would play the
    /// lost sound and start a reconnect); then, under the connections' lock, every microphone
    /// and screen capture off and the connections taken; then the teardowns. And every
    /// `connection-lost` goes by `emit_lost`, which says nothing while the app quits.
    #[test]
    fn a_quit_closes_every_microphone_takes_every_connection_and_loses_none() {
        let src = include_str!("network.rs");
        let code = &src[..src.find("pub(crate) mod tests {").expect("the tests")];
        let body = |from: &str| -> &str {
            let at = code.find(from).expect(from);
            let body = &code[at..];
            &body[..body.find("\n}\n").expect("the end of the fn")]
        };
        let quit = body("pub(crate) async fn quit_all(");
        let pos = |s: &str| {
            quit.find(s)
                .unwrap_or_else(|| panic!("quit_all does not {s}"))
        };
        let flag = pos("QUITTING.store(true");
        let lock = pos("state.connections.write().await");
        let mic = pos("c.transmitting.store(false");
        let share = pos("c.screen_share_active.store(false");
        let take = pos("conns.drain()");
        let locked = lock + quit[lock..].find("\n    };").expect("the lock's block");
        let bye = pos("teardown(");
        assert!(flag < lock, "the flag after the connections");
        assert!(
            lock < mic && lock < share && mic < take && share < take && take < locked,
            "the microphones are not all closed under the lock, before the connections go"
        );
        assert!(locked < bye, "a teardown under the connections' lock");
        assert!(
            !quit[..take].contains("return"),
            "quit_all returns before it takes the connections"
        );

        let undone = body("pub(crate) fn quit_undone(");
        let again = undone
            .find("QUITTING.store(false")
            .expect("quit_undone keeps quitting");
        assert!(
            again
                < undone
                    .find("emit_lost(")
                    .expect("quit_undone tells nothing")
        );

        // Every `connection-lost` goes by `emit_lost`, which goes by the flag
        let lost = body("fn emit_lost(");
        assert!(
            lost.contains("lost_unless(&QUITTING,"),
            "emit_lost asks no flag"
        );
        assert!(lost.contains("\"connection-lost\""));
        assert_eq!(
            code.matches("\"connection-lost\"").count(),
            1,
            "a connection-lost told past emit_lost"
        );
        let quitting = AtomicBool::new(false);
        let mut told = Vec::new();
        lost_unless(&quitting, "s", "Server closed connection".into(), |p| {
            told.push(p)
        });
        assert_eq!(told.len(), 1, "a lost link was not told");
        assert_eq!(told[0]["reason"], "Server closed connection");
        quitting.store(true, Ordering::SeqCst);
        lost_unless(&quitting, "s", "Server closed connection".into(), |p| {
            told.push(p)
        });
        assert_eq!(
            told.len(),
            1,
            "a quit's own goodbye was told as a lost link"
        );
    }

    /// S-045: a share's 60 fps (with its bursts) always passes; a flood of
    /// frames is held to `MAX_VIEW_FPS` a second.
    #[test]
    fn general_asks_no_bundles_and_a_room_asks_only_its_own() {
        assert!(!asks_bundles(true, 0, 0), "General, standing in it");
        assert!(!asks_bundles(true, 0, 5), "General, seen from a room");
        assert!(!asks_bundles(true, 7, 5), "someone else's room");
        assert!(asks_bundles(true, 5, 5), "the room we stand in");
        // An older relay's apps expect the whole mesh
        assert!(asks_bundles(false, 0, 0));
        assert!(asks_bundles(false, 7, 5));
    }

    /// A member as the relay lists one.
    fn listed(user_id: u32, channel_id: u32, shares_history: bool) -> UserInfo {
        UserInfo {
            user_id,
            username: format!("u{user_id}"),
            channel_id,
            is_muted: false,
            is_deafened: false,
            is_screen_sharing: false,
            is_admin: false,
            shares_history,
            account: None,
            is_moderator: false,
            badges: vec![],
        }
    }

    /// The frames after `Authenticated` the old-path gates read: no `GroupKeys` (a relay below
    /// 26), the switch off, the switch on.
    fn first_frames() -> [ServerMessage; 3] {
        let keys = |on| ServerMessage::GroupKeys {
            on,
            run: [7; 16],
            clock: 0,
        };
        [
            ServerMessage::ChannelList { channels: vec![] },
            keys(false),
            keys(true),
        ]
    }

    /// A member's own stores, with their pre-keys, to open a session with them and read what
    /// reaches them over it.
    fn peer_stores(user_id: u32) -> voipc_crypto::SignalStores {
        let ik = voipc_crypto::generate_identity_key_pair();
        let mut stores = voipc_crypto::SignalStores::new(&ik, 1000 + user_id);
        stores.own_user_id = user_id;
        voipc_crypto::prekey::generate_prekeys(&mut stores, &ik).unwrap();
        stores
    }

    /// The live task's frames over `secs` seconds from `from`: each second, as many as it
    /// sends before it has none (`live_task`).
    fn live_frames(
        signal: &std::sync::Mutex<SignalState>,
        from: u64,
        secs: u64,
    ) -> Vec<ClientMessage> {
        let mut out = Vec::new();
        for s in 0..secs {
            for _ in 0..8 {
                let frame = with_keys(signal, |stores, keying| {
                    keying.live_next_frame(
                        stores,
                        from + s * 1000,
                        true,
                        voipc_crypto::channel_state::WRAPS_A_FRAME,
                    )
                })
                .flatten();
                let Some(frame) = frame else { break };
                out.push(frame);
            }
        }
        out
    }

    /// What a direct message from member 1 reads as to the member it went to.
    async fn read_as(peer: &mut voipc_crypto::SignalStores, dm: &ClientMessage) -> Vec<u8> {
        let ClientMessage::SendEncryptedDirectMessage {
            target_user_id,
            ciphertext,
            message_type,
        } = dm
        else {
            panic!("not a direct message: {dm:?}");
        };
        assert_eq!(*target_user_id, peer.own_user_id);
        voipc_crypto::session::decrypt_message(peer, 1, ciphertext, *message_type)
            .await
            .unwrap()
    }

    /// Spec §5.9: a voice join under the group key is one welcome in all. The room we stand in
    /// asks no member's bundle, at its roster or at a `UserJoined` (both ask here), while the
    /// old path's room still does, with no `GroupKeys` or `on: false`. A text channel keeps its
    /// own rule under every switch: on the live path no text channel's list asks any, so its
    /// case shows on an older relay's rule, which asks the whole mesh.
    #[tokio::test]
    async fn under_the_group_key_a_voice_join_asks_no_bundles_but_a_text_channel_and_the_old_path_do(
    ) {
        const TEXT: u32 = 4;
        for first in first_frames() {
            for (proto, channel, text) in [
                (PROTOCOL_VERSION, ROOM, false),
                (LIVE_PATH_SINCE - 1, TEXT, true),
            ] {
                let mut sig = SignalState {
                    initialized: true,
                    ..Default::default()
                };
                sig.gk.first_frame(&first);
                let gk_room = sig.gk.on() && !text;
                let signal = Arc::new(std::sync::Mutex::new(sig));
                let (tx, mut rx) = mpsc::unbounded_channel();
                let tcp_tx = ControlTx::new(tx, proto);
                let member = listed(2, channel, true);
                let one = std::slice::from_ref(&member);
                ask_listed_bundles(channel, text, ROOM, one, 1, &signal, &tcp_tx).await;
                let sent: Vec<Vec<u8>> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
                if gk_room {
                    assert!(sent.is_empty(), "the room, after {first:?}: {sent:?}");
                    continue;
                }
                assert_eq!(sent.len(), 1, "channel {channel}, after {first:?}");
                if proto == PROTOCOL_VERSION {
                    assert!(matches!(
                        voipc_protocol::codec::decode_client_msg(&sent[0][4..]).unwrap(),
                        ClientMessage::RequestPreKeyBundle { target_user_id: 2 }
                    ));
                }
            }
        }
    }

    /// Plan 2k (the history hand-off, DM path) under the group key: entering a voice room asks
    /// its sharers for its recent chat at once and sealed, since no sender key comes to wait
    /// for. A sharer we hold a session with gets the ask as a direct message, one we do not
    /// gets a bundle asked to open one, a member who does not share gets nothing, and no plain
    /// frame goes. On the old path, with no `GroupKeys` or `on: false`, the entry only lines
    /// the sharers up for their sender keys (`take_history_wanted`), as before.
    #[tokio::test(flavor = "multi_thread")]
    async fn under_the_group_key_entering_a_voice_room_asks_its_sharers_sealed() {
        let (own, held, unheld, quiet) = (1u32, 2u32, 3u32, 4u32);
        let users = [
            listed(own, ROOM, true),
            listed(held, ROOM, true),
            listed(unheld, ROOM, true),
            listed(quiet, ROOM, false),
        ];
        for first in first_frames() {
            let mut peer = peer_stores(held);
            let bundle = voipc_crypto::prekey::bundle(&peer).unwrap();
            let own_ik = voipc_crypto::generate_identity_key_pair();
            let mut stores = voipc_crypto::SignalStores::new(&own_ik, 1001);
            stores.own_user_id = own;
            voipc_crypto::session::establish_session(&mut stores, held, &bundle)
                .await
                .unwrap();
            let mut sig = SignalState {
                stores: Some(stores),
                initialized: true,
                ..Default::default()
            };
            sig.session_up(held);
            sig.channels
                .set_members(ROOM, users.iter().map(|u| u.user_id));
            sig.gk.first_frame(&first);
            let group_key = sig.gk.on();
            let signal = Arc::new(std::sync::Mutex::new(sig));
            let (tx, mut rx) = mpsc::unbounded_channel();
            let tcp_tx = ControlTx::new(tx, PROTOCOL_VERSION);

            let sources = history_sources_of(&users, own);
            assert_eq!(sources, HashSet::from([held, unheld]));
            ask_room_history(&signal, &tcp_tx, ROOM, sources).await;
            assert_eq!(rx.try_recv().ok(), None, "no plain ask, after {first:?}");
            let out = live_frames(&signal, voipc_crypto::time::now_millis(), 3);
            let bundles: Vec<u32> = out
                .iter()
                .filter_map(|m| match m {
                    ClientMessage::RequestPreKeyBundle { target_user_id } => Some(*target_user_id),
                    _ => None,
                })
                .collect();
            let dms: Vec<&ClientMessage> = out
                .iter()
                .filter(|m| matches!(m, ClientMessage::SendEncryptedDirectMessage { .. }))
                .collect();
            if !group_key {
                assert!(
                    bundles.is_empty() && dms.is_empty(),
                    "after {first:?}: {out:?}"
                );
                let mut sig = signal.lock().unwrap();
                assert!(sig.channels.take_history_wanted(ROOM, held));
                assert!(sig.channels.take_history_wanted(ROOM, unheld));
                continue;
            }
            assert_eq!(bundles, [unheld], "{out:?}");
            assert_eq!(dms.len(), 1, "{out:?}");
            let read = read_as(&mut peer, dms[0]).await;
            assert!(matches!(
                voipc_crypto::open_sealed(&read),
                Some(voipc_crypto::Sealed::Ask { channel_id: ROOM })
            ));
            // Nothing lined up for a sender key that never comes
            let mut sig = signal.lock().unwrap();
            assert!(!sig.channels.take_history_wanted(ROOM, held));
        }
    }

    /// The manual resync (`request_channel_history` asks through `ask_history`) in a voice room
    /// under the group key reaches a member we hold no session with: sealed, it asks their
    /// bundle, and once the session is up the ask goes as a direct message they read as one.
    /// With no `GroupKeys` or `on: false` it asks only who holds a session already, so nobody
    /// here. A text channel's ask went sealed before and still does. Under the new-member wait,
    /// which refuses a direct message, a plain frame asks a member with a session, as before.
    #[tokio::test(flavor = "multi_thread")]
    async fn under_the_group_key_a_resync_in_a_voice_room_reaches_a_member_with_no_session_sealed()
    {
        let (own, member) = (1u32, 2u32);
        for first in first_frames() {
            for text in [false, true] {
                let mut peer = peer_stores(member);
                let bundle = voipc_crypto::prekey::bundle(&peer).unwrap();
                let own_ik = voipc_crypto::generate_identity_key_pair();
                let mut stores = voipc_crypto::SignalStores::new(&own_ik, 1001);
                stores.own_user_id = own;
                let mut sig = SignalState {
                    stores: Some(stores),
                    initialized: true,
                    ..Default::default()
                };
                sig.gk.first_frame(&first);
                let sealed = text || sig.gk.on();
                let signal = Arc::new(std::sync::Mutex::new(sig));
                let (tx, mut rx) = mpsc::unbounded_channel();
                let tcp_tx = ControlTx::new(tx, PROTOCOL_VERSION);

                let asked = ask_history(&signal, &tcp_tx, ROOM, &[member], text)
                    .await
                    .unwrap();
                assert_eq!(rx.try_recv().ok(), None, "no plain ask");
                if !sealed {
                    assert!(asked.is_empty(), "nobody with a session, after {first:?}");
                    continue;
                }
                assert_eq!(asked, [member], "text {text}, after {first:?}");
                let t0 = voipc_crypto::time::now_millis();
                let out = live_frames(&signal, t0, 1);
                assert!(
                    matches!(
                        out.as_slice(),
                        [ClientMessage::RequestPreKeyBundle { target_user_id }] if *target_user_id == member
                    ),
                    "{out:?}"
                );
                // Their bundle comes: the session the ask waits for
                let mut stores = signal.lock().unwrap().stores.take().unwrap();
                voipc_crypto::session::establish_session(&mut stores, member, &bundle)
                    .await
                    .unwrap();
                {
                    let mut sig = signal.lock().unwrap();
                    sig.stores = Some(stores);
                    sig.session_up(member);
                }
                let out = live_frames(&signal, t0 + 1000, 1);
                assert_eq!(out.len(), 1, "{out:?}");
                let read = read_as(&mut peer, &out[0]).await;
                assert!(matches!(
                    voipc_crypto::open_sealed(&read),
                    Some(voipc_crypto::Sealed::Ask { channel_id: ROOM })
                ));

                // The new-member wait: a plain frame, to the member who has a session now
                signal.lock().unwrap().direct_held = true;
                let asked = ask_history(&signal, &tcp_tx, ROOM, &[member, 3], text)
                    .await
                    .unwrap();
                assert_eq!(asked, [member]);
                let plain = rx.try_recv().unwrap();
                assert!(matches!(
                    voipc_protocol::codec::decode_client_msg(&plain[4..]).unwrap(),
                    ClientMessage::RequestChannelHistory { channel_id: ROOM, target_user_id } if target_user_id == member
                ));
            }
        }
    }

    /// The "waiting for the key" warning is taken back by the first frame with a key, also
    /// when the press that said it ended first: under the group key no handover takes it
    /// back (the keys' arrival does since, `gk_net::install_voice`), and it stayed up for the
    /// whole call.
    #[test]
    fn a_said_wait_for_the_key_is_taken_back_by_the_next_frame_with_one() {
        let said = AtomicBool::new(false);
        let t0 = std::time::Instant::now();
        let at = |ms| t0 + std::time::Duration::from_millis(ms);
        // One press: its frames wait, and the warning goes once, after 2 s
        let (mut since, mut emitted) = (None, false);
        assert!(!key_news(false, &mut since, &mut emitted, &said, at(0)));
        assert!(!key_news(false, &mut since, &mut emitted, &said, at(2000)));
        assert!(
            key_news(false, &mut since, &mut emitted, &said, at(2001)),
            "said after 2 s"
        );
        assert!(
            !key_news(false, &mut since, &mut emitted, &said, at(3000)),
            "said once a wait"
        );
        // It ends, the welcome lands, and the next press's first frame takes it back, once
        let (mut since, mut emitted) = (None, false);
        assert!(
            key_news(true, &mut since, &mut emitted, &said, at(9000)),
            "taken back"
        );
        assert!(
            !key_news(true, &mut since, &mut emitted, &said, at(9020)),
            "once"
        );
        // A wait under 2 s says nothing, either way
        let (mut since, mut emitted) = (None, false);
        assert!(
            !key_news(false, &mut since, &mut emitted, &said, at(10_000)),
            "a short wait"
        );
        assert!(
            !key_news(true, &mut since, &mut emitted, &said, at(11_000)),
            "nothing to take back"
        );
    }

    /// A key job's frames go one at a time, however long the job: a seat frame queued in
    /// the middle waits for one key frame at most, with no lanes and no reorder.
    #[tokio::test]
    async fn a_seat_passes_a_big_key_job() {
        let (tx, rx) = mpsc::unbounded_channel();
        let tcp_tx = ControlTx::new(tx, PROTOCOL_VERSION);
        let (mut read, write) = tokio::io::duplex(1 << 20);
        let writer = tokio::spawn(control_writer_task(write, rx, tcp_tx.queued.clone()));
        let key_frame = ClientMessage::DistributeSenderKeys {
            channel_id: 1,
            keys: vec![(2, 2, vec![0; 256])],
        };
        let seat = ClientMessage::JoinChannel {
            channel_id: 9,
            password: None,
        };
        // What `live_task` does: each frame out of the queue before the next goes in
        let job = {
            let tcp_tx = tcp_tx.clone();
            tokio::spawn(async move {
                for _ in 0..6 {
                    tcp_tx.drained().await;
                    tcp_tx.send(&key_frame).unwrap();
                }
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let queued = tcp_tx.queued.load(Ordering::Relaxed);
        assert!(queued <= 1, "{queued} frames waiting ahead of a seat");
        tcp_tx.send(&seat).unwrap();
        job.await.unwrap();
        tcp_tx.drained().await;
        assert_eq!(tcp_tx.queued.load(Ordering::Relaxed), 0);

        let mut buf = BytesMut::new();
        let mut frames = Vec::new();
        while frames.len() < 7 {
            read.read_buf(&mut buf).await.unwrap();
            while let Some(frame) = try_decode_frame(&mut buf).unwrap() {
                frames.push(voipc_protocol::codec::decode_client_msg(&frame).unwrap());
            }
        }
        let at = frames
            .iter()
            .position(|m| matches!(m, ClientMessage::JoinChannel { .. }))
            .unwrap();
        assert!(at < 6, "the seat waited for the whole job: frame {at}");
        drop(tcp_tx);
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn waiting_for_the_queue_ends_when_the_writer_has_gone() {
        let (tx, rx) = mpsc::unbounded_channel();
        let tcp_tx = ControlTx::new(tx, PROTOCOL_VERSION);
        tcp_tx.send(&ClientMessage::Disconnect).unwrap();
        drop(rx);
        tokio::time::timeout(std::time::Duration::from_secs(1), tcp_tx.drained())
            .await
            .expect("no writer left to wait for");
    }

    #[test]
    fn a_viewer_decodes_no_more_frames_than_any_share_sends() {
        let t0 = std::time::Instant::now();
        let mut steady = FrameBudget::new(t0);
        for i in 0..600u64 {
            let at = t0 + std::time::Duration::from_micros(i * 1_000_000 / 60);
            assert!(steady.take(at), "frame {i} of a 60 fps share");
        }
        let mut flood = FrameBudget::new(t0);
        let mut passed = 0;
        for i in 0..10_000u64 {
            // 10 000 frames a second, for a second
            if flood.take(t0 + std::time::Duration::from_micros(i * 100)) {
                passed += 1;
            }
        }
        // One burst's worth plus a second's rate, give or take a frame
        assert!(passed <= 2 * MAX_VIEW_FPS as usize + 1, "{passed}");
        assert!(passed >= 2 * MAX_VIEW_FPS as usize - 1, "{passed}");
    }

    /// D1-05: a microphone the system refuses says where to allow it, in any
    /// language Windows words E_ACCESSDENIED in; other errors stay as said.
    #[test]
    fn a_blocked_microphone_says_where_to_allow_it() {
        let ru = "A backend-specific error has occurred: Отказано в доступе. (0x80070005)";
        for raw in [ru, "Permission denied (os error 13)"] {
            let said = mic_error_text(raw);
            assert!(said.contains("blocking the microphone"), "{said}");
        }
        assert_eq!(mic_error_text("no input device"), "no input device");
    }

    #[test]
    fn an_address_is_split_only_where_it_is_unambiguous() {
        assert_eq!(
            parse_address("example.com:9987"),
            Ok(("example.com".into(), 9987))
        );
        assert_eq!(parse_address("[::1]:9000"), Ok(("::1".into(), 9000)));
        // H5-09: this was host ":" and port 1
        assert!(parse_address("::1").is_err());
        assert!(parse_address("::1:9987").is_err());
        assert!(
            parse_address("example.com").is_err(),
            "the port is required here"
        );
        assert!(parse_address(":9987").is_err());
    }

    #[test]
    fn a_flooding_server_runs_out_of_budget_and_an_honest_one_never_does() {
        let t0 = std::time::Instant::now();
        let mut inbound = Inbound::new(t0);
        // A burst the size of the bucket goes through at once…
        for _ in 0..INBOUND_BURST as usize {
            assert!(inbound.take(t0));
        }
        // …and the next message in the same instant is over
        assert!(!inbound.take(t0), "a line-rate flood was never cut off");
        // A second later there is a second's worth again
        let t1 = t0 + std::time::Duration::from_secs(1);
        for _ in 0..INBOUND_PER_SEC as usize {
            assert!(inbound.take(t1));
        }
        assert!(!inbound.take(t1));
        // A busy relay at a tenth of the rate, for a minute, is never refused
        let mut honest = Inbound::new(t0);
        for i in 0..6000u64 {
            let at = t0 + std::time::Duration::from_millis(i * 10);
            assert!(
                honest.take(at),
                "an honest relay was cut off at message {i}"
            );
        }
    }

    /// The pacer is what keeps an honest client's busy connect — a pre-key
    /// bundle per person, then a sender key per person per channel — from
    /// being dropped frame by frame by a budget it cannot see.
    #[test]
    fn the_control_pacer_stays_under_what_the_server_accepts() {
        assert!(
            ControlPacer::RATE < voipc_protocol::codec::CONTROL_MSGS_PER_SEC as f64,
            "pacing at or above the server's own rate paces nothing"
        );
        let start = tokio::time::Instant::now();
        let mut pacer = ControlPacer::new(start);
        // A burst goes out at once — that is what a connect looks like...
        let burst = ControlPacer::RATE as usize;
        for _ in 0..burst {
            assert!(pacer.take(start).is_zero());
        }
        // ...and the rest is spread, at the rate and not faster.
        let mut waited = std::time::Duration::ZERO;
        for _ in 0..burst * 2 {
            waited += pacer.take(start + waited);
        }
        let seconds = waited.as_secs_f64();
        assert!(
            (1.9..2.1).contains(&seconds),
            "{seconds} s for two seconds' traffic"
        );
    }

    /// The media receive path reads the key generation and the sender's nonce
    /// prefix straight out of the datagram, because parsing a whole
    /// `VoicePacket` per packet would allocate on the hot path. Nothing in the
    /// compiler checks those two offsets against what the sender writes, and
    /// getting either wrong is silent: every packet simply fails to decrypt,
    /// which looks exactly like a key that has not arrived yet.
    #[test]
    fn the_hand_parsed_media_header_matches_what_a_sender_writes() {
        use voipc_protocol::voice::{VoicePacket, ENCRYPTED_VOICE_HEADER_SIZE};

        let (session_id, sequence, key_id, stream_id) = (7u32, 99u32, 3u16, 0xDEAD_BEEFu32);
        let buf =
            VoicePacket::encrypted_voice(session_id, sequence, key_id, stream_id, vec![1, 2, 3])
                .to_bytes();

        assert_eq!(
            u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]),
            session_id
        );
        assert_eq!(
            u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]),
            sequence
        );
        assert_eq!(u16::from_be_bytes([buf[9], buf[10]]), key_id);
        assert_eq!(
            u32::from_be_bytes([buf[11], buf[12], buf[13], buf[14]]),
            stream_id
        );
        assert_eq!(&buf[ENCRYPTED_VOICE_HEADER_SIZE..], &[1, 2, 3]);
    }
    use std::time::Duration;

    fn sample(rtt_ms: u64, lost: u64, sent: u64) -> PathSample {
        PathSample {
            rtt: Duration::from_millis(rtt_ms),
            lost_packets: lost,
            sent_packets: sent,
        }
    }

    #[test]
    fn congestion_needs_real_loss_or_a_growing_queue() {
        let min_rtt = Duration::from_millis(20);
        let prev = sample(20, 0, 1_000);

        // A quiet second: no loss, RTT at the session minimum
        assert!(!congested(&prev, &sample(20, 0, 1_500), min_rtt));
        // One lost packet in 500 is normal wireless noise, not congestion
        assert!(!congested(&prev, &sample(20, 1, 1_500), min_rtt));
        // 1% of the window lost
        assert!(congested(&prev, &sample(20, 5, 1_500), min_rtt));
        // RTT doubled (the 2× branch, which decides while min_rtt is large)
        assert!(congested(&prev, &sample(200, 0, 1_500), min_rtt));
        // Doubling a tiny min_rtt is not enough on its own: +100 ms is the floor
        assert!(!congested(&prev, &sample(50, 0, 1_500), min_rtt));
        assert!(congested(&prev, &sample(150, 0, 1_500), min_rtt));
        // On a link whose minimum is already high, doubling is the wider bound,
        // so +100 ms of jitter is not yet congestion
        let far = Duration::from_millis(300);
        assert!(!congested(&prev, &sample(450, 0, 1_500), far));
        assert!(congested(&prev, &sample(700, 0, 1_500), far));
    }

    #[test]
    fn majority_of_viewers_steps_the_share_down() {
        assert!(majority_reached(1, 1)); // the only viewer
        assert!(majority_reached(1, 2)); // half of two is a majority here
        assert!(!majority_reached(1, 3)); // one of three is not
        assert!(majority_reached(2, 3));
        assert!(!majority_reached(2, 5));
        assert!(majority_reached(3, 5));
        // No viewer count seen yet: trust the report we did get
        assert!(majority_reached(1, 0));
        assert!(!majority_reached(0, 0));
    }

    /// A state with no geometry, so a layer's gains are its own volume and pan
    /// and nothing else — which is what makes the sums below readable.
    fn flat_state() -> crate::app_state::SpatialState {
        crate::app_state::SpatialState::default()
    }

    fn layer(volume: f32, pan: f32, delay_frames: u8) -> l4f_audio::spatial::Source {
        l4f_audio::spatial::Source {
            volume,
            pan,
            delay_frames,
            direct: true,
            ..Default::default()
        }
    }

    #[test]
    fn every_layer_is_another_render_of_the_same_voice() {
        // One speaker, heard twice at once: the phone in the left ear and the
        // person themselves across the room. Both come out of one Opus frame.
        let sp = flat_state();
        let mut layers = Vec::new();
        let specs = [layer(1.0, -1.0, 0), layer(0.5, 1.0, 0)];
        let pcm = vec![0.25f32; 960];
        let mut stereo = vec![0.0f32; 1920];

        let played = mix_layers(
            &mut layers,
            &specs,
            &sp,
            &mut stereo,
            Some(&pcm),
            1.0,
            false,
            false,
            0,
            0,
            std::time::Instant::now(),
        );
        assert!(played);
        assert_eq!(layers.len(), 2, "a chain per layer, grown on demand");
        // Hard left and hard right, so each ear carries exactly one of them
        let root2 = core::f32::consts::SQRT_2;
        assert!(
            (stereo[0] - 0.25 * root2).abs() < 1e-5,
            "left ear: {}",
            stereo[0]
        );
        assert!(
            (stereo[1] - 0.25 * 0.5 * root2).abs() < 1e-5,
            "right ear: {}",
            stereo[1]
        );
    }

    #[test]
    fn a_delayed_layer_arrives_late_and_keeps_playing_after_the_voice_stops() {
        // The radio double: one voice reaching you twice, once through the air
        // and once a beat later over the radio.
        let sp = flat_state();
        let mut layers = Vec::new();
        let specs = [layer(1.0, 0.0, 2)];
        let pcm = vec![0.25f32; 960];
        let now = std::time::Instant::now();
        let mut run = |frame: Option<&[f32]>| {
            let mut stereo = vec![0.0f32; 1920];
            mix_layers(
                &mut layers,
                &specs,
                &sp,
                &mut stereo,
                frame,
                1.0,
                false,
                false,
                0,
                0,
                now,
            );
            stereo[0]
        };

        // Two frames held back: nothing comes out yet
        assert_eq!(run(Some(&pcm)), 0.0);
        assert_eq!(run(Some(&pcm)), 0.0);
        assert!(run(Some(&pcm)).abs() > 0.1, "the delay never let go");
        // And the line drains after the speaker stops, rather than being cut
        assert!(run(None).abs() > 0.1, "the tail of the delay was dropped");
        assert!(run(None).abs() > 0.1);
        assert_eq!(run(None), 0.0, "a drained line kept playing");
    }

    #[test]
    fn a_shorter_delay_takes_effect_without_waiting_for_a_pause() {
        // The line pops one frame per push, so it keeps whatever length it grew
        // to: a mod dropping `delay` from 100 ms to 40 left the layer arriving
        // 100 ms late for the rest of the sentence.
        let mut layer = LayerMix::default();
        let frame = |n: f32| vec![n; 4];
        for i in 0..5 {
            layer.delayed(Some(&frame(i as f32)), 5);
        }
        assert_eq!(layer.ring.len(), 5, "the line did not fill");
        // Same tick the mod shortens it: the surplus is dropped, and what comes
        // out is one frame old rather than five
        let out = layer
            .delayed(Some(&frame(5.0)), 1)
            .expect("nothing came out");
        assert_eq!(out[0], 4.0, "the layer stayed at the old delay");
        assert_eq!(layer.ring.len(), 1);
        // And zero clears it entirely, as it always did
        assert!(layer.delayed(Some(&frame(6.0)), 0).is_none());
        assert!(layer.ring.is_empty());
    }

    #[test]
    fn dropping_a_layer_drops_its_chain() {
        let sp = flat_state();
        let mut layers = Vec::new();
        let pcm = vec![0.25f32; 960];
        let mut stereo = vec![0.0f32; 1920];
        let now = std::time::Instant::now();
        let three = [layer(1.0, 0.0, 0), layer(1.0, 0.0, 0), layer(1.0, 0.0, 0)];
        mix_layers(
            &mut layers,
            &three,
            &sp,
            &mut stereo,
            Some(&pcm),
            1.0,
            false,
            false,
            0,
            0,
            now,
        );
        assert_eq!(layers.len(), 3);
        mix_layers(
            &mut layers,
            &[],
            &sp,
            &mut stereo,
            Some(&pcm),
            1.0,
            false,
            false,
            0,
            0,
            now,
        );
        assert!(layers.is_empty(), "a layer the game dropped kept its chain");
    }

    #[test]
    fn only_an_ask_we_made_lately_lets_a_server_seat_us() {
        assert!(!voice_ask_fresh(0, 50_000), "never asked");
        assert!(voice_ask_fresh(40_000, 40_000));
        assert!(voice_ask_fresh(40_000, 40_000 + VOICE_ASK_TTL_MS - 1));
        assert!(!voice_ask_fresh(40_000, 40_000 + VOICE_ASK_TTL_MS), "stale");
        // A clock that stepped back is not an ask from the future
        assert!(voice_ask_fresh(40_000, 39_000));
        // Two joins clicked within one round trip: two seats, each with its ask (review F7-R1)
        let asks = VoiceAsks::default();
        ask_voice(&asks);
        ask_voice(&asks);
        assert!(take_voice_ask(&asks), "the first seat");
        assert!(take_voice_ask(&asks), "the second seat");
        assert!(!take_voice_ask(&asks), "a third, unasked, is refused");
    }

    /// The relay that carries the call moved it into another of its rooms with no ask, and
    /// the open microphone went along (dive 6 F7). No honest relay does: it seats a session
    /// only where it asked, or kicks it to the lobby.
    #[test]
    fn a_relay_moving_the_call_needs_an_ask_too() {
        assert!(seat_wants_ask(2, 1, true), "the call moved to another room");
        // Controls: the room the call stands in (a roster refresh) and the lobby (a leave, a
        // kick) need none; a seat on a connection without the call needs one, as before
        assert!(!seat_wants_ask(1, 1, true));
        assert!(!seat_wants_ask(0, 1, true));
        assert!(!seat_wants_ask(0, 0, false));
        assert!(seat_wants_ask(2, 0, false));
        assert!(
            seat_wants_ask(1, 1, false),
            "the same room while voice is elsewhere"
        );
    }

    /// Past 8 viewers the relay counts the reports itself: the same majority steps the
    /// share down.
    #[test]
    fn a_loss_summary_of_a_majority_steps_the_share_down() {
        let loss = AtomicU64::new(0);
        assert!(!loss_summary_steps_down(3, 9, &loss, 1_000));
        assert_eq!(loss.load(Ordering::Relaxed), 0);
        assert!(loss_summary_steps_down(5, 9, &loss, 2_000));
        assert_eq!(loss.load(Ordering::Relaxed), 2_000);
        assert!(!loss_summary_steps_down(0, 1_000, &loss, 3_000));
        assert_eq!(loss.load(Ordering::Relaxed), 2_000);
    }

    /// The relay's voice-loss summary (protocol 27): a lossy path turns our voice's burst
    /// protection on for the encoder to follow, and gives the uplink figure, which goes
    /// once no summary came for 3 s (we stopped talking).
    #[test]
    fn a_voice_loss_summary_protects_our_voice_and_shows_the_uplink() {
        use l4f_audio::encoder::{LossReport, Protection};
        let q = VoiceQuality::default();
        assert_eq!(q.uplink_percent(1_000), None);
        q.on_summary(
            LossReport {
                listeners: 3,
                ..Default::default()
            },
            1_000,
        );
        assert_eq!(q.protection.get(), Protection::Fec);
        assert_eq!(q.uplink_percent(1_500), Some(0));
        q.on_summary(
            LossReport {
                uplink_permille: 64,
                listeners: 3,
                ..Default::default()
            },
            2_000,
        );
        assert_eq!(q.protection.get(), Protection::Dred);
        assert_eq!(q.uplink_percent(2_500), Some(6));
        assert_eq!(q.uplink_percent(2_000 + UPLINK_FIGURE_MS), None);
        // A listener's lossy downlink protects too, and shows no uplink loss
        let q = VoiceQuality::default();
        q.on_summary(
            LossReport {
                listeners: 2,
                lossy_listeners: 1,
                worst_downlink_permille: 120,
                ..Default::default()
            },
            1_000,
        );
        assert_eq!(q.protection.get(), Protection::Dred);
        assert_eq!(q.uplink_percent(1_000), Some(0));
    }

    /// The call's stats panel (1.15 T5.1): every lost voice frame lands in exactly one of
    /// FEC, DRED, PLC and stall; screen-share audio is not the call; the playback holes and
    /// the relay's listener counts come through; and nothing of it is a new number on the
    /// wire (it is read from counts this device already keeps).
    #[test]
    fn the_call_stats_split_every_lost_frame_once() {
        use l4f_audio::encoder::LossReport;
        use l4f_audio::jitter::PopKind;
        use l4f_audio::voice_mix::LaneEvents as _;
        let (played, lost) = (AtomicU32::new(0), AtomicU32::new(0));
        let q = VoiceQuality::default();
        let mut ev = PlayedLost {
            played: &played,
            lost: &lost,
            quality: &q,
            voice: true,
        };
        for _ in 0..10 {
            ev.ready();
        }
        ev.lost(PopKind::LostGap, true); // the next packet's FEC
        ev.lost(PopKind::LostGap, true); // a later packet's DRED
        ev.dred();
        ev.lost(PopKind::LostGap, false); // PLC
        ev.lost(PopKind::LostResync, false); // PLC
        ev.lost(PopKind::StallPlc, false); // a stall
        ev.rebuffer();
        // Screen-share audio counts in the old pair only
        ev.voice = false;
        ev.lost(PopKind::StallPlc, false);
        ev.dred();
        ev.rebuffer();
        q.jitter_frames.store(3, Ordering::Relaxed);
        let stats = crate::commands::CallStats::of(&q, 1_000);
        assert_eq!(
            stats,
            crate::commands::CallStats {
                frames: 15,
                network_lost: 4,
                fec: 1,
                dred: 1,
                plc: 2,
                stall: 1,
                rebuffers: 1,
                underruns: 0,
                jitter_ms: 60,
                uplink_percent: None,
                listeners: None,
                lossy_listeners: None,
            }
        );
        assert_eq!(
            stats.fec + stats.dred + stats.plc + stats.stall,
            lost.load(Ordering::Relaxed) - 1,
            "the voice lanes' lost frames, split once"
        );
        q.on_summary(
            LossReport {
                uplink_permille: 20,
                listeners: 4,
                lossy_listeners: 1,
                ..Default::default()
            },
            2_000,
        );
        let stats = crate::commands::CallStats::of(&q, 2_500);
        assert_eq!(
            (stats.uplink_percent, stats.listeners, stats.lossy_listeners),
            (Some(2), Some(4), Some(1))
        );
        // The listener counts go with the uplink figure, after 3 s of no summary
        let stats = crate::commands::CallStats::of(&q, 2_000 + UPLINK_FIGURE_MS);
        assert_eq!((stats.uplink_percent, stats.listeners), (None, None));
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !done() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what} within 5 s"));
    }

    /// The edge watchdog's stamp comes from a whole frame of the watched share that
    /// decrypted, from the edge link in force: a frame that does not decrypt leaves it,
    /// and one an older link queued never gets to the assembler.
    #[tokio::test]
    async fn only_a_frame_that_decrypts_feeds_the_edge_watchdog() {
        const CHANNEL: u32 = 3;
        const SHARER: u32 = 7;
        let key = MediaKey::new(CHANNEL, 1, SHARER, [5; 32]);
        let forged = MediaKey::new(CHANNEL, 1, SHARER, [6; 32]);
        let frame = |frame_id: u32, key: &MediaKey| {
            let aad = voipc_crypto::build_aad(CHANNEL, 0x14, SHARER);
            let sealed =
                voipc_crypto::media_encrypt(key, 11, frame_id, 0, &aad, b"a keyframe").unwrap();
            VideoPacket::encrypted_fragment(true, SHARER, frame_id, 0, 1, 0, 1, 11, sealed)
                .to_bytes()
        };
        let mut ring = MediaKeyRing::default();
        assert!(ring.install(key.clone(), CHANNEL));
        let watching = Arc::new(AtomicU32::new(SHARER));
        let edge_view::Pipes {
            out, gen, video_in, ..
        } = edge_view::Pipes::new(watching.clone());
        let stamp = Arc::new(AtomicU64::new(0));
        let received = Arc::new(AtomicU32::new(0));
        let bytes = Arc::new(AtomicU64::new(0));
        let (_core, core_rx) = mpsc::channel(8);
        let (decode_tx, _decode_rx) = mpsc::channel(8);
        let (tx, _control) = mpsc::unbounded_channel();
        tokio::spawn(video_stream_receiver_task(
            VideoIn::Tunnel(core_rx),
            video_in,
            stamp.clone(),
            decode_tx,
            Arc::new(std::sync::Mutex::new(ring)),
            Arc::new(AtomicU32::new(CHANNEL)),
            received.clone(),
            Arc::default(),
            bytes.clone(),
            ControlTx::new(tx, PROTOCOL_VERSION),
            watching,
            Arc::default(),
        ));
        gen.store(1, Ordering::Release);

        out.video.send((1, vec![frame(1, &key)])).await.unwrap();
        until("the first frame", || stamp.load(Ordering::Relaxed) > 0).await;
        stamp.store(0, Ordering::Relaxed);

        let before = bytes.load(Ordering::Relaxed);
        out.video.send((1, vec![frame(2, &forged)])).await.unwrap();
        until("the forged frame read", || {
            bytes.load(Ordering::Relaxed) > before
        })
        .await;
        assert_eq!(
            stamp.load(Ordering::Relaxed),
            0,
            "a frame that does not decrypt"
        );

        out.video.send((0, vec![frame(3, &key)])).await.unwrap();
        out.video.send((1, vec![frame(4, &key)])).await.unwrap();
        until("the last frame", || stamp.load(Ordering::Relaxed) > 0).await;
        assert_eq!(
            received.load(Ordering::Relaxed),
            2,
            "frames 1 and 4: the older link's 3 never came in"
        );
    }

    #[test]
    fn only_a_keyframe_after_the_last_gap_resumes_rendering() {
        // (gap_before, is_keyframe) per frame, every one decoding fine
        let run = |fs: &[(bool, bool)]| {
            fs.iter()
                .fold(true, |ok, &(gap, key)| chain_intact(ok, gap, key, true))
        };
        // A keyframe queued before a loss does not vouch for what follows it
        assert!(!run(&[(false, true), (true, false), (false, false)]));
        assert!(run(&[(true, false), (false, true), (false, false)]));
        assert!(run(&[(true, true)]));
        assert!(
            !chain_intact(true, false, false, false),
            "a failed decode breaks it"
        );
    }

    // ── Voice under the group key (plan part 5) ──

    /// The room of the group-key tests.
    pub(crate) const ROOM: u32 = 9;

    /// An epoch of the room as `GroupKeying` holds it: `(e, D_e, CK_e)`.
    pub(crate) type Epoch = (u32, [u8; 32], [u8; 32]);

    /// The seat of member `sid`, by the roster: member 1 is signed in, so its account names
    /// it; the others are named by their connection.
    fn seat(sid: u32) -> (u32, voipc_crypto::group_key::MemberId, [u8; 8]) {
        use voipc_crypto::group_key::MemberId;
        let m = match sid {
            1 => MemberId::Account([1; 16]),
            u => MemberId::Conn(u),
        };
        (sid, m, [sid as u8; 8])
    }

    /// The room's keys as `GroupKeying` hands them to member `own` (`GkOut::voice`, which
    /// `gk_net` installs): the epochs it holds, its own seat and the roster's.
    pub(crate) fn voice_keys(
        own: u32,
        epochs: &[Epoch],
        roster: &[u32],
    ) -> voipc_crypto::group_state::VoiceKeys {
        use voipc_crypto::group_key::GroupKind;
        let (_, m, tag) = seat(own);
        voipc_crypto::group_state::VoiceKeys {
            channel_id: ROOM,
            group: voipc_crypto::group_state::group_id(GroupKind::Voice, "", &[7; 16], ROOM),
            gen: [3; 16],
            epochs: epochs
                .iter()
                .map(|(e, d_e, ck)| (*e, *d_e, voipc_crypto::account::Zeroizing::new(*ck)))
                .collect(),
            own: (m, tag),
            seats: roster.iter().map(|u| seat(*u)).collect(),
            switch_at: 0,
            new_generation: false,
        }
    }

    /// One member's voice path: the ring its receive and send sites share.
    struct App {
        sid: u32,
        ring: Arc<std::sync::Mutex<MediaKeyRing>>,
        sequence: AtomicU32,
    }

    impl App {
        fn new(sid: u32) -> App {
            App {
                sid,
                ring: Arc::default(),
                sequence: AtomicU32::new(1),
            }
        }

        /// What `GroupKeying` hands it: a welcome, a roster, an opening.
        fn take(&self, epochs: &[Epoch], roster: &[u32]) {
            let keys = voice_keys(self.sid, epochs, roster);
            assert!(self.ring.lock().unwrap().install_gk(&keys, ROOM));
        }

        /// A voice frame, sealed as the capture thread seals one.
        fn speak(&self) -> Vec<u8> {
            let ring = self.ring.lock().unwrap();
            let (key, stream) = (ring.current().unwrap(), ring.stream_id());
            let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
            let aad = voipc_crypto::build_aad(ROOM, 0x05, self.sid);
            let sealed =
                voipc_crypto::media_encrypt(key, stream, sequence, 0, &aad, b"opus").unwrap();
            VoicePacket::encrypted_voice(self.sid, sequence, key.key_id, stream, sealed).to_bytes()
        }

        /// A position beacon, from the beacon task's own send.
        fn beacon(&self) -> Vec<u8> {
            let (tx, mut rx) = mpsc::channel(1);
            let room = AtomicU32::new(ROOM);
            send_position_parts(
                &tx,
                &self.ring,
                self.sid,
                &room,
                &self.sequence,
                [1., 2., 3.],
            );
            rx.try_recv().unwrap()
        }

        /// Whether a voice frame or a beacon opens here, read as the datagram receiver
        /// reads one.
        fn hears(&self, buf: &[u8]) -> bool {
            let at = |i: usize| u32::from_be_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]);
            let key_id = u16::from_be_bytes([buf[9], buf[10]]);
            let header = voipc_protocol::voice::ENCRYPTED_VOICE_HEADER_SIZE;
            let mut ring = self.ring.lock().unwrap();
            let opened = open_media(
                &mut ring,
                ROOM,
                buf[0],
                at(1),
                at(11),
                key_id,
                (at(5), 0),
                &buf[header..],
            );
            opened.is_some_and(|o| o.is_ok())
        }
    }

    /// Plan part 5 (the V3 row's three-member room): three apps on the paths the native app
    /// sends and receives on. Each derives its own key from its seat and every other one the
    /// same key from the roster, after a join as before it. After a leave the others go to the
    /// next epoch, which the leaver cannot open, and the leaver's own frames open nowhere.
    #[test]
    fn under_the_group_key_members_hear_each_other_after_a_join_and_a_leaver_no_next_epoch() {
        let e1: Epoch = (1, rand::random(), rand::random());
        let e2: Epoch = (2, rand::random(), rand::random());
        let (a, b, c) = (App::new(1), App::new(2), App::new(3));
        a.take(&[e1], &[1, 2]);
        b.take(&[e1], &[1, 2]);
        assert!(b.hears(&a.speak()) && a.hears(&b.speak()) && a.hears(&b.beacon()));

        // C joins: its welcome brings it the epoch, the roster brings its seat to the others
        c.take(&[e1], &[1, 2, 3]);
        a.take(&[e1], &[1, 2, 3]);
        b.take(&[e1], &[1, 2, 3]);
        for (from, to) in [(&a, &b), (&a, &c), (&b, &a), (&b, &c), (&c, &a), (&c, &b)] {
            assert!(to.hears(&from.speak()), "{} hears {}", to.sid, from.sid);
            assert!(to.hears(&from.beacon()), "{} places {}", to.sid, from.sid);
        }
        let (own, stream) = {
            let ring = c.ring.lock().unwrap();
            (ring.current().unwrap().key_bytes, ring.stream_id())
        };
        for other in [&a, &b] {
            let mut ring = other.ring.lock().unwrap();
            let derived = ring.get_for(ROOM, c.sid, stream, 1).unwrap();
            assert_eq!(derived.key_bytes, own, "the joiner's key, derived alike");
        }
        let in_flight = a.speak();

        // C leaves: the opening commit's epoch reaches A and B only
        a.take(&[e1, e2], &[1, 2]);
        b.take(&[e1, e2], &[1, 2]);
        let (from_a, from_b) = (a.speak(), b.speak());
        assert_eq!(
            u16::from_be_bytes([from_a[9], from_a[10]]),
            2,
            "the next epoch"
        );
        assert!(b.hears(&from_a) && a.hears(&from_b) && b.hears(&a.beacon()));
        assert!(
            b.hears(&in_flight),
            "a frame in flight under the epoch before"
        );
        assert!(
            !c.hears(&from_a) && !c.hears(&from_b) && !c.hears(&b.beacon()),
            "the leaver opens no frame of the next epoch"
        );
        assert!(
            !a.hears(&c.speak()) && !b.hears(&c.speak()),
            "and the roster seats it no more"
        );
    }

    /// With no group key (a relay below 26, or `GroupKeys {on: false}`) every receive site
    /// opens what it did before: under the room's key of the generation the packet names,
    /// whoever sent it.
    #[test]
    fn without_the_group_key_every_receive_site_opens_under_the_rooms_key() {
        let (a, b) = (App::new(1), App::new(2));
        for app in [&a, &b] {
            let key = MediaKey::new(ROOM, 4, 1, [9; 32]);
            assert!(app.ring.lock().unwrap().install(key, ROOM));
        }
        assert!(b.hears(&a.speak()) && a.hears(&b.speak()) && a.hears(&b.beacon()));
        let stranger = App::new(3);
        let other = MediaKey::new(ROOM, 5, 1, [8; 32]);
        assert!(stranger.ring.lock().unwrap().install(other, ROOM));
        assert!(!a.hears(&stranger.speak()), "a generation not held");
    }

    /// Plan part 5: under the group key no sender key and no media key goes to a member of
    /// the room we stand in (a join, a bundle answered, a key to reciprocate all hand them on
    /// here). On the old path, with no `GroupKeys` or `on: false`, the same member gets both.
    #[tokio::test(flavor = "multi_thread")]
    async fn under_the_group_key_no_sender_or_media_key_goes_to_a_member() {
        let (own, peer) = (1u32, 2u32);
        let own_ik = voipc_crypto::generate_identity_key_pair();
        let peer_ik = voipc_crypto::generate_identity_key_pair();
        let mut peer_stores = voipc_crypto::SignalStores::new(&peer_ik, 1002);
        voipc_crypto::prekey::generate_prekeys(&mut peer_stores, &peer_ik).unwrap();
        let bundle = voipc_crypto::prekey::bundle(&peer_stores).unwrap();
        let first_frames = [
            ServerMessage::ChannelList { channels: vec![] },
            ServerMessage::GroupKeys {
                on: false,
                run: [7; 16],
                clock: 0,
            },
            ServerMessage::GroupKeys {
                on: true,
                run: [7; 16],
                clock: 0,
            },
        ];
        for first in first_frames {
            let mut stores = voipc_crypto::SignalStores::new(&own_ik, 1001);
            stores.own_user_id = own;
            voipc_crypto::session::establish_session(&mut stores, peer, &bundle)
                .await
                .unwrap();
            let mut sig = SignalState {
                stores: Some(stores),
                ..Default::default()
            };
            sig.channels.set_members(ROOM, [own, peer]);
            sig.gk.first_frame(&first);
            let group_key = sig.gk.on();
            let signal = Arc::new(std::sync::Mutex::new(sig));
            let ring = Arc::new(std::sync::Mutex::new(MediaKeyRing::default()));
            let key = MediaKey::new(ROOM, 0, own, [4; 32]);
            assert!(ring.lock().unwrap().install(key, ROOM));
            let (tx, mut rx) = mpsc::unbounded_channel();
            let tcp_tx = ControlTx::new(tx, PROTOCOL_VERSION);
            distribute_sender_key_to_user(ROOM, peer, own, &signal, &ring, &tcp_tx).await;
            let sent: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
                .map(|f| voipc_protocol::codec::decode_client_msg(&f[4..]).unwrap())
                .collect();
            let handed = sent.iter().any(|m| {
                matches!(m, ClientMessage::DistributeSenderKey { target_user_id, .. } if *target_user_id == peer)
            }) && sent.iter().any(|m| {
                matches!(m, ClientMessage::DistributeMediaKey { target_user_id, .. } if *target_user_id == peer)
            });
            if group_key {
                assert!(sent.is_empty(), "under the group key: {sent:?}");
            } else {
                assert!(handed, "the old path, after {first:?}: {sent:?}");
            }
        }
    }

    /// Plan part 5: a share is watched under its sharer's own key, its fragments sealed as
    /// the share's send site seals them (`current()`, the ring's stream), through the real
    /// video receiver. A sharer the viewer's roster does not seat shows nothing.
    #[tokio::test]
    async fn under_the_group_key_a_share_is_watched_under_its_sharers_own_key() {
        let e1: Epoch = (1, rand::random(), rand::random());
        let (sharer, viewer, outsider) = (App::new(1), App::new(2), App::new(3));
        sharer.take(&[e1], &[1, 2]);
        viewer.take(&[e1], &[1, 2]);
        outsider.take(&[e1], &[1, 2, 3]);
        let keyframe = |app: &App, frame_id: u32| {
            let ring = app.ring.lock().unwrap();
            let (key, stream) = (ring.current().unwrap(), ring.stream_id());
            let aad = voipc_crypto::media_keys::build_aad(ROOM, 0x14, app.sid);
            let sealed =
                voipc_crypto::media_encrypt(key, stream, frame_id, 0, &aad, b"a keyframe").unwrap();
            VideoPacket::encrypted_fragment(
                true, app.sid, frame_id, 0, 1, 0, key.key_id, stream, sealed,
            )
            .to_bytes()
        };
        let watching = Arc::new(AtomicU32::new(sharer.sid));
        let pipes = edge_view::Pipes::new(watching.clone());
        let received = Arc::new(AtomicU32::new(0));
        let bytes = Arc::new(AtomicU64::new(0));
        let (core, core_rx) = mpsc::channel(8);
        let (decode_tx, _decode_rx) = mpsc::channel(8);
        let (tx, _control) = mpsc::unbounded_channel();
        tokio::spawn(video_stream_receiver_task(
            VideoIn::Tunnel(core_rx),
            pipes.video_in,
            Arc::default(),
            decode_tx,
            viewer.ring.clone(),
            Arc::new(AtomicU32::new(ROOM)),
            received.clone(),
            Arc::default(),
            bytes.clone(),
            ControlTx::new(tx, PROTOCOL_VERSION),
            watching,
            Arc::default(),
        ));

        core.send(keyframe(&sharer, 1)).await.unwrap();
        until("the sharer's frame", || {
            received.load(Ordering::Relaxed) == 1
        })
        .await;
        let before = bytes.load(Ordering::Relaxed);
        core.send(keyframe(&outsider, 2)).await.unwrap();
        until("the outsider's frame read", || {
            bytes.load(Ordering::Relaxed) > before
        })
        .await;
        core.send(keyframe(&sharer, 3)).await.unwrap();
        until("the sharer's next frame", || {
            received.load(Ordering::Relaxed) > 1
        })
        .await;
        assert_eq!(
            received.load(Ordering::Relaxed),
            2,
            "the outsider's frame never came together"
        );
    }
}
