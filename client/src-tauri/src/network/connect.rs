//! Opening a connection: the link and the sign-in (again at an older relay's protocol), what the relay
//! said of itself, who we are on it, the tasks wired to its handles, and what the relay is told of us.

use super::*;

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
    let secrets = Wipe(account);
    let SignedIn {
        mut conn,
        control_send,
        control_recv,
        buf,
        session,
        proto,
        relay_version,
    } = sign_in_any(
        &Dial {
            state,
            app: &app_handle,
            address: &address,
            username: &username,
            host: &host,
            port,
            accept_invalid_certs,
        },
        &secrets,
        &signal,
    )
    .await?;
    let (user_id, session_id, account, file_limits, emote_access, guest_may_share) = session;

    info!(user_id, session_id, "authenticated with server");
    tell_relay_terms(
        &app_handle,
        &address,
        &file_limits,
        &emote_access,
        proto,
        &relay_version,
    );

    who_we_are(state, &address, &signal, user_id, proto, &account)?;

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

    // Shared state for media encryption and transmit control
    let transmitting = Arc::new(AtomicBool::new(false));
    let current_media_key = Arc::new(std::sync::Mutex::new(MediaKeyRing::default()));
    let current_channel_id = Arc::new(AtomicU32::new(0));

    // The screen share's handles, ours and the one we watch: made once here, and every task
    // below takes its handles from this one set (the control reader resets them on a channel
    // change, the encode thread reads the loss and the viewers, the receivers count)
    #[cfg_attr(target_os = "android", allow(unused_mut))]
    let mut screen = ShareHandles::new();
    // Our share's sound in stereo only towards a relay whose viewers all decode it so (row 5.3)
    #[cfg(not(target_os = "android"))]
    {
        screen.sound_channels = crate::screenshare::sound_channels(proto);
    }

    // Video decode channel — assembled video frames sent to a blocking decode task
    // to avoid stalling the UDP receiver (which also handles voice).
    // Tuple: (frame_data, is_keyframe, gap_before), in order, so the decode task
    // sees each loss exactly where it happened.
    let (video_decode_tx, video_decode_rx) = mpsc::channel::<(Vec<u8>, bool, bool)>(64);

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
            share_volume: state.share_volume.clone(),
            share_sound_clock: state.share_sound_clock.clone(),
            share_played: Default::default(),
            voice_frames_played: voice_frames_played.clone(),
            voice_frames_lost: voice_frames_lost.clone(),
            voice_quality: voice_quality.clone(),
            share_sound: screen.share_sound.clone(),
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
                    tokio::spawn(video_stream_sender_task(
                        connection.clone(),
                        video_rx,
                        screen.video_in_flight.clone(),
                    )),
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
    } = edge_view::Pipes::new(screen.watching_user_id.clone());
    let last_good_frame_ms = Arc::new(AtomicU64::new(0));
    let (edge_cmd, edge_cmd_rx) = mpsc::channel::<EdgeCmd>(32);
    let edge_handle = tokio::spawn(edge_view::run(
        edge_cmd_rx,
        edge_view::Ctx {
            tunnel,
            tcp_tx: tcp_tx.clone(),
            out: edge_out,
            gen: edge_gen,
            watching: screen.watching_user_id.clone(),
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
    // The cameras we watch (1.17): their tiles, and the task that tells the relay
    let cameras = super::camera_view::CameraView::new(
        user_id,
        tcp_tx.clone(),
        is_voice.clone(),
        super::camera_view::emit_of(&app_handle, &server),
        super::camera_view::picture_out(&app_handle, &server),
    );
    // Media that does not open: told to the page, and the room's keys asked again
    let key_health = Arc::new(super::key_health::KeyHealth::of(
        gk.clone(),
        cameras.clone(),
    ));
    let cameras_handle = tokio::spawn(super::camera_view::tick_task(cameras.clone()));
    // How long the TCP fallback's socket holds our video: the camera's lane times it with
    // pings, whose pongs the datagram receiver hands back (camera/probe.rs)
    let tunnel_probes = Arc::new(super::camera::probe::TunnelProbes::default());
    // Our own camera (1.17): its frames on their own lane under the share's, and the watch on
    // its device
    #[cfg(not(target_os = "android"))]
    let (camera, camera_handles) = {
        use super::camera::{camera_stream_task, camera_tunnel_task, CameraLane, Tunnel, Way};
        let (camera_tx, camera_rx) = mpsc::channel(super::camera::FRAMES_QUEUED);
        let camera_in_flight = Arc::new(super::VideoInFlight::default());
        let (send, way) = match &conn {
            Conn::Quic(quic) => (
                tokio::spawn(camera_stream_task(
                    quic.connection.clone(),
                    camera_rx,
                    camera_in_flight.clone(),
                )),
                Way::Streams,
            ),
            Conn::Tunnel(lanes) => (
                tokio::spawn(camera_tunnel_task(lanes.video.clone(), camera_rx)),
                Way::Tunnel(Tunnel {
                    lane: lanes.video.clone(),
                    probes: tunnel_probes.clone(),
                    pings: voice_tx.clone(),
                    session_id,
                }),
            ),
        };
        let camera = super::camera::OwnCamera::new(
            super::camera_view::emit_of(&app_handle, &server),
            tcp_tx.clone(),
            is_voice.clone(),
            current_channel_id.clone(),
            super::camera::Sending {
                session_id,
                media_key: current_media_key.clone(),
                lane: CameraLane {
                    tx: camera_tx,
                    share_tx: video_tx.clone(),
                    share_in_flight: screen.video_in_flight.clone(),
                    in_flight: camera_in_flight,
                    way,
                },
                preview: super::camera::own_picture_out(&app_handle, &server),
            },
        );
        let watch = tokio::spawn(super::camera::device_task(camera.clone()));
        (camera, [send, watch])
    };
    #[cfg(target_os = "android")]
    let (camera, camera_handles) = (
        super::camera::OwnCamera::new(
            super::camera_view::emit_of(&app_handle, &server),
            tcp_tx.clone(),
            is_voice.clone(),
            current_channel_id.clone(),
        ),
        [],
    );
    let cx = ConnCtx {
        app: app_handle.clone(),
        server: server.clone(),
        own_user_id: user_id,
        media_key: current_media_key.clone(),
        channel_id: current_channel_id.clone(),
        signal: signal.clone(),
        tcp_tx: tcp_tx.clone(),
        screen: screen.clone(),
        cameras: cameras.clone(),
        camera: camera.clone(),
        spatial: spatial.clone(),
        channels: channels_snapshot.clone(),
        is_voice: is_voice.clone(),
        voice_asked_at: voice_asked_at.clone(),
        transmitting: transmitting.clone(),
        account: account.clone(),
        files: files.clone(),
        edge_cmd,
        gk: gk.clone(),
        key_health: key_health.clone(),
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
        let watching_uid = screen.watching_user_id.clone();
        let watch_codec = screen.watching_codec.clone();
        let video_res = screen.video_resolution.clone();
        let needs_kf = screen.needs_keyframe.clone();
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
        screen.audio_recv_count.clone(),
        current_media_key.clone(),
        current_channel_id.clone(),
        spatial.clone(),
        server.clone(),
        is_voice.clone(),
        tunnel.then_some(tunnel_probes),
        key_health.clone(),
    ));
    let video_recv_handle = tokio::spawn(video_stream_receiver_task(
        video_in,
        edge_video_in,
        last_good_frame_ms,
        video_decode_tx,
        current_media_key.clone(),
        current_channel_id.clone(),
        screen.video_frames_received.clone(),
        screen.video_frames_dropped.clone(),
        screen.video_bytes_received.clone(),
        tcp_tx.clone(),
        screen.watching_user_id.clone(),
        screen.needs_keyframe.clone(),
        cameras.clone(),
        key_health.clone(),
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
            screen.active.clone(),
            screen.loss_ms.clone(),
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
            cameras_handle,
        ]
        .into_iter()
        .chain(camera_handles)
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
        watching_user_id: None,
        capture_session: None,
        screen,
        cameras,
        camera,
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

    tell_our_state(state, &tcp, may_share).await;

    Ok(user_id)
}

/// Where a connect goes and as whom, for its sign-in (rule 7).
#[derive(Clone, Copy)]
pub(super) struct Dial<'a> {
    state: &'a AppState,
    pub(super) app: &'a tauri::AppHandle,
    pub(super) address: &'a str,
    pub(super) username: &'a str,
    host: &'a str,
    port: u16,
    accept_invalid_certs: bool,
}

/// What the sign-in grants: user id, session id, the account's link (none for a guest), file
/// limits, emote access, whether a guest may share.
type Granted = (
    u32,
    u32,
    Option<Arc<crate::account::AccountLink>>,
    Option<voipc_protocol::types::FileLimits>,
    Option<voipc_protocol::types::EmoteAccess>,
    bool,
);

/// What a connect has once the relay let us in: the link, what was read past the sign-in, the
/// session, and the protocol spoken, with the relay's version where it is older than ours.
struct SignedIn {
    conn: Conn,
    control_send: Box<dyn AsyncWrite + Send + Unpin>,
    control_recv: Box<dyn AsyncRead + Send + Unpin>,
    buf: BytesMut,
    session: Granted,
    proto: u32,
    relay_version: Option<String>,
}

/// Who one connect attempt signs in as: an account, by its secrets (copied only once the link is
/// up), or a guest, with the bundle of the keys made for it before dialing.
enum Who<'a> {
    Account(&'a crate::account::AccountArgs),
    Guest(PreKeyBundleData),
}

/// The account's secrets for a connect, wiped when it ends.
struct Wipe(Option<crate::account::AccountArgs>);
impl Drop for Wipe {
    fn drop(&mut self) {
        if let Some(args) = self.0.take() {
            args.wipe();
        }
    }
}

/// The link and the sign-in, as an account or as a guest; a relay of an older protocol that
/// refuses the first try is tried again at its own.
async fn sign_in_any(
    d: &Dial<'_>,
    secrets: &Wipe,
    signal: &Arc<std::sync::Mutex<SignalState>>,
) -> Result<SignedIn, String> {
    let Dial {
        state,
        app: app_handle,
        address,
        username,
        host,
        port,
        accept_invalid_certs,
    } = *d;
    let mut proto = PROTOCOL_VERSION;
    let mut relay_version = None;
    let (conn, control_send, control_recv, buf, session) = loop {
        // Who signs in. A guest gets a fresh identity per attempt, made before dialing: the
        // relay's clock for the first frame starts with the session (`guest_keys`). An
        // account's comes out of its vault during the sign-in, and its stores are made then
        // (`account::sign_in` calls `init_signal` itself).
        let who = match &secrets.0 {
            Some(args) => Who::Account(args),
            None => Who::Guest(guest_keys(signal).await?),
        };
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
        ) = crate::transport::connect(host, port, accept_invalid_certs).await?;
        // A self-signed server met for the first time: what was pinned, for the
        // person to compare with the operator's `voipc-server cert fingerprint`
        if let Some(fingerprint) = first_pin {
            emit_server(
                app_handle,
                address,
                "tofu-pinned",
                serde_json::json!({ "fingerprint": fingerprint }),
            );
        }

        // Whatever arrives after the sign-in in the same read goes on to the
        // reader with the rest.
        let mut buf = BytesMut::with_capacity(4096);
        let attempt = match who {
            Who::Account(args) => crate::account::sign_in(
                state,
                app_handle,
                address,
                username,
                args.clone(),
                signal,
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
            Who::Guest(bundle) => guest_sign_in(
                d,
                bundle,
                signal,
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
    Ok(SignedIn {
        conn,
        control_send,
        control_recv,
        buf,
        session,
        proto,
        relay_version,
    })
}

/// What the relay said of itself, to the page: its files, its emotes, its protocol.
fn tell_relay_terms(
    app_handle: &tauri::AppHandle,
    address: &str,
    file_limits: &Option<voipc_protocol::types::FileLimits>,
    emote_access: &Option<voipc_protocol::types::EmoteAccess>,
    proto: u32,
    relay_version: &Option<String>,
) {
    // Whether this relay keeps files, and how large: the composer's to know
    emit_server(app_handle, address, "file-limits", file_limits.clone());
    // Whether this relay has emotes, and how large one may be (never the token)
    emit_server(
        app_handle,
        address,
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
        app_handle,
        address,
        "relay-version",
        serde_json::json!({ "protocol": proto, "version": relay_version }),
    );
}

/// Who we are on this relay, to the connection's own Signal state; on the live path its clock
/// starts, metered or not, with what the last connection of this account here kept
/// (`kept::take_kept`).
fn who_we_are(
    state: &AppState,
    address: &str,
    signal: &std::sync::Mutex<SignalState>,
    user_id: u32,
    proto: u32,
    account: &Option<Arc<crate::account::AccountLink>>,
) -> Result<(), String> {
    // The Signal state is this connection's own from birth, so all it needs
    // now is to know who we are here.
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
            kept::take_kept(state, address, link, &mut sig);
        }
    }
    Ok(())
}

/// What the relay is told of us once we are in: muted, deafened, whether we answer for recent chat.
async fn tell_our_state(state: &AppState, tcp: &ControlTx, may_share: bool) {
    // Notify server of our mute/deafen state
    if state.is_muted.load(Ordering::Relaxed) {
        let _ = send_tcp_message(tcp, &ClientMessage::SetMuted { muted: true }).await;
    }
    if state.is_deafened.load(Ordering::Relaxed) {
        let _ = send_tcp_message(tcp, &ClientMessage::SetDeafened { deafened: true }).await;
    }
    // ...and whether we answer requests for recent chat, so the people here
    // can see who asking would reach. A switch that does not count here reads as
    // off: the relay is not told it is on.
    let enabled = state.config().share_channel_history && may_share;
    let _ = send_tcp_message(tcp, &ClientMessage::SetHistorySharing { enabled }).await;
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
