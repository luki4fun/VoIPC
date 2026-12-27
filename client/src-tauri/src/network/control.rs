//! The control stream: framed messages out (`ControlTx`, paced), the reader in with its inbound
//! budget, and the `ConnCtx` it hands the handlers.

use super::*;

/// The control stream's queue, and the protocol the relay at its end speaks:
/// an older relay gets its own shapes (`voipc_protocol::compat`, 1.6).
#[derive(Clone)]
pub struct ControlTx {
    tx: mpsc::UnboundedSender<Vec<u8>>,
    proto: u32,
    /// Frames queued and not yet written: `drained`.
    pub(super) queued: Arc<AtomicUsize>,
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
pub(super) struct ControlPacer {
    tokens: f64,
    last: tokio::time::Instant,
}

impl ControlPacer {
    /// Four fifths of what the server allows. The fifth is for the difference
    /// between two clocks and for the keepalives we do not count here.
    pub(super) const RATE: f64 = voipc_protocol::codec::CONTROL_MSGS_PER_SEC as f64 * 0.8;

    pub(super) fn new(now: tokio::time::Instant) -> Self {
        Self {
            tokens: Self::RATE,
            last: now,
        }
    }

    /// Take a token for one message and say how long it has to wait for it.
    /// Pure, so the arithmetic is checkable without a clock.
    pub(super) fn take(&mut self, now: tokio::time::Instant) -> std::time::Duration {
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
    pub(super) async fn acquire(&mut self) {
        let wait = self.take(tokio::time::Instant::now());
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

/// Control writer task: sends encoded messages from the channel to the control
/// stream, at a rate the server will accept (see `ControlPacer`).
pub(super) async fn control_writer_task<W: AsyncWrite + Unpin>(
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
/// What one connection's control stream works with: the app, the server, and the handles to
/// the state its tasks share. Built once in `connect_to_server`; the reader and the handlers it
/// calls take it instead of a parameter each (CLAUDE.md rule 7, as `GkLink`).
#[derive(Clone)]
pub(crate) struct ConnCtx {
    pub(crate) app: tauri::AppHandle,
    pub(crate) server: Arc<str>,
    /// Ours on this connection: the relay's number for us since `Authenticated`.
    pub(crate) own_user_id: u32,
    pub(crate) media_key: Arc<std::sync::Mutex<MediaKeyRing>>,
    /// The voice channel we stand in (0: none).
    pub(crate) channel_id: Arc<AtomicU32>,
    pub(crate) signal: Arc<std::sync::Mutex<SignalState>>,
    pub(crate) tcp_tx: ControlTx,
    /// The screen share's handles: ours, and whose share we watch (0: none) with its codec.
    pub(crate) screen: crate::app_state::ShareHandles,
    /// The cameras we watch on this connection.
    pub(crate) cameras: Arc<super::camera_view::CameraView>,
    /// Our own camera on this connection.
    pub(crate) camera: Arc<super::camera::OwnCamera>,
    pub(crate) spatial: Arc<std::sync::Mutex<crate::app_state::SpatialState>>,
    /// The channel list as the relay last sent it.
    pub(crate) channels: Arc<std::sync::Mutex<Vec<ChannelInfo>>>,
    /// This connection carries the call. Everything a game hears about comes from the voice
    /// connection only (the handlers' `in_voice`): a user id here means nothing on the server
    /// the game is playing on.
    pub(crate) is_voice: Arc<AtomicBool>,
    pub(crate) voice_asked_at: Arc<VoiceAsks>,
    pub(crate) transmitting: Arc<AtomicBool>,
    pub(crate) account: Option<Arc<crate::account::AccountLink>>,
    pub(crate) files: Arc<crate::files::Files>,
    pub(crate) edge_cmd: mpsc::Sender<EdgeCmd>,
    pub(crate) gk: crate::gk_net::GkLink,
    /// Media we cannot open on this connection (`key_health.rs`).
    pub(crate) key_health: Arc<super::key_health::KeyHealth>,
    pub(crate) voice_quality: Arc<VoiceQuality>,
}

pub(super) async fn control_reader_task<R: AsyncRead + Unpin>(
    mut read_half: R,
    mut buf: BytesMut,
    cx: ConnCtx,
) {
    // What the reader itself uses, under the names it always had; the handler takes `cx`
    let ConnCtx {
        app: app_handle,
        signal,
        tcp_tx,
        server,
        is_voice,
        transmitting,
        account,
        files,
        ..
    } = cx.clone();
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
                            handle_server_message(msg, &cx).await;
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
pub(super) const INBOUND_PER_SEC: f64 = 1000.0;

pub(super) const INBOUND_BURST: f64 = 5000.0;

/// A token bucket over one connection's control messages.
pub(super) struct Inbound {
    tokens: f64,
    at: std::time::Instant,
}

impl Inbound {
    pub(super) fn new(now: std::time::Instant) -> Self {
        Self {
            tokens: INBOUND_BURST,
            at: now,
        }
    }

    /// Take one message; false once the server has outrun the budget.
    pub(super) fn take(&mut self, now: std::time::Instant) -> bool {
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
