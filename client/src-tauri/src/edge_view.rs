//! Watching a share from a media edge (1.15, protocol 26): the native twin of
//! `client/src/web/backend/edge-view.ts`.
//!
//! A relay with an edge pool places some viewers of a big share on an edge. Right after
//! `WatchingScreenShare` it sends `WatchAt { edge: Some(view) }`, and from then on that
//! share's frames come from the edge, not over the session's own connection. This task
//! owns that second link. The control reader hands it an [`EdgeCmd`] for each word of
//! the relay's; it dials the edge (`transport::connect_edge`, trusting only the
//! certificate hashes the relay sent), shows the ticket, waits for `Ready`, and then
//! forwards the edge's video records and screen-audio datagrams into the receiver tasks
//! that read the relay's ([`merged`]). The assembler, the decryption and the jitter
//! buffers are the ones they always were.
//!
//! An edge cannot read a frame or make one: the media key comes from the sharer. What
//! it can do is drop, stall or replay, so the app keeps an eye on it and tells the relay
//! (`ClientMessage::EdgeFailed`), which moves it elsewhere:
//! - at once when the connect, the hello or `Ready` fails, or when the view the relay
//!   sent is not one to dial at all (`valid_edge_view`);
//! - after [`EDGE_SILENT_MS`] with no whole, decrypted frame of the share, or
//!   [`EDGE_STALLED_MS`] with none after one. The video receiver stamps
//!   `last_good_frame_ms` when one is put together; records, screen audio and frames that
//!   do not decrypt never do, so an edge that forwards audio or garbage alone is caught too;
//! - [`ENDED_GRACE_MS`] after the edge ended the link itself, if the relay has not said
//!   where to go by then (it usually has: it revoked the ticket first);
//! - and once more every [`EDGE_SILENT_MS`] while the relay does not answer, which it
//!   does not while the share itself sends nothing.
//!
//! A hostile relay can send the app to any host. It is dialled only for a share the
//! person chose to watch, at most once every [`CONNECT_SPACING_MS`], and shown nothing
//! but the ticket the relay gave.

use std::future::Future;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use bytes::Bytes;
use rustls::pki_types::ServerName;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{info, warn};
use wtransport::{Connection, RecvStream, SendStream, VarInt};

use voipc_protocol::messages::ClientMessage;
use voipc_protocol::pool::{
    self, EdgeViewMsg, ViewerMsg, MAX_CERT_HASHES, MAX_POOL_FRAME, MAX_TICKET_BYTES,
};
use voipc_protocol::types::EdgeView;

use crate::network::ControlTx;
use crate::transport::{self, Quic, VideoIn};

/// No first whole, decrypted frame of the share for this long from an edge that said
/// `Ready`: the relay is told, and told again after as long once more while it does not
/// answer. The edge asks for a keyframe as it says `Ready`, so a first frame is a matter
/// of a round trip and its own transfer.
pub const EDGE_SILENT_MS: u64 = 10_000;
/// The same once the edge delivered a frame. It works then, and a viewer whose link cannot
/// carry the share still gets a keyframe and nothing more until the sharer's next one, up to
/// 30 s later (`voipc_share::keys::PERIODIC_KEY`), which itself takes a while over such a
/// link. An edge that dies ends the link before that (its QUIC connection times out).
pub const EDGE_STALLED_MS: u64 = 45_000;
/// At most one edge connect per this long on a connection. A relay that keeps sending
/// the app elsewhere gets one handshake every 5 s out of it, no more.
pub const CONNECT_SPACING_MS: u64 = 5_000;
/// How long the app waits for the relay's word after an edge ended the link itself.
pub const ENDED_GRACE_MS: u64 = 5_000;
/// Bound for the hello: the ticket out and `Ready` back.
const READY_TIMEOUT: Duration = Duration::from_secs(5);
/// How often the timers are looked at.
const TICK: Duration = Duration::from_millis(250);

/// Milliseconds on this process's monotonic clock, never 0: the clock the video
/// receiver stamps good frames by and the timers here count on.
pub fn now_ms() -> u64 {
    static START: LazyLock<std::time::Instant> = LazyLock::new(std::time::Instant::now);
    START.elapsed().as_millis() as u64 + 1
}

/// What the control reader tells the edge task.
#[derive(Debug)]
pub enum EdgeCmd {
    /// `WatchAt { edge: Some(view) }` for the share being watched: fetch it from there.
    Open {
        sharer: u32,
        placement: u64,
        view: EdgeView,
    },
    /// The share comes over the session again (`WatchAt { edge: None }`), or is not
    /// watched from there any more (`StoppedWatchingScreenShare`, `WatchingScreenShare`).
    Close,
}

/// Whether a view the relay sent is one to dial: a DNS name or a bare IP literal, a
/// port, one to four certificate hashes (32 bytes each, by type) and a ticket of at most
/// `pool::MAX_TICKET_BYTES`. Anything else counts as a failed edge, reported at once.
pub(crate) fn valid_edge_view(view: &EdgeView) -> bool {
    let host = !view.host.is_empty()
        && view.host.len() <= 253
        && ServerName::try_from(view.host.as_str()).is_ok();
    host && view.port != 0
        && (1..=MAX_CERT_HASHES).contains(&view.cert_hashes.len())
        && view.ticket.len() <= MAX_TICKET_BYTES
}

/// Whether the edge in force has gone silent. After its `Ready` (`ready_ms`) or the last
/// `EdgeFailed` about it (`failed_ms`, so a relay that does not answer hears it again), no
/// whole, decrypted frame of the share for [`EDGE_SILENT_MS`]; after a frame (`good_ms`, the
/// last one), none for [`EDGE_STALLED_MS`].
pub(crate) fn edge_failed_due(
    now_ms: u64,
    ready_ms: u64,
    good_ms: u64,
    failed_ms: Option<u64>,
) -> bool {
    let asked = failed_ms.map_or(ready_ms, |failed| failed.max(ready_ms));
    if good_ms > asked {
        now_ms.saturating_sub(good_ms) >= EDGE_STALLED_MS
    } else {
        now_ms.saturating_sub(asked) >= EDGE_SILENT_MS
    }
}

// ── The receivers' side ──────────────────────────────────────────────────

/// Media of one kind from the edge links on its way to the receiver task that reads the
/// relay's. Each item carries the generation of the link it came on.
pub struct EdgeIn<T> {
    rx: mpsc::Receiver<(u32, T)>,
    gen: Arc<AtomicU32>,
    watching: Arc<AtomicU32>,
}

impl<T: FromShare> EdgeIn<T> {
    /// The next item of the link in force that belongs to the share being watched;
    /// `None` once the edge task has gone. Items of an older link are dropped here, so
    /// what an edge sent before a new `WatchAt` moved us, or before the link was closed,
    /// never reaches the assembler. Nothing is awaited once an item is taken.
    pub async fn next(&mut self) -> Option<T> {
        loop {
            let (gen, item) = self.rx.recv().await?;
            if gen != self.gen.load(Ordering::Acquire) {
                continue;
            }
            if let Some(item) = item.of_share(self.watching.load(Ordering::Relaxed)) {
                return Some(item);
            }
        }
    }
}

/// What an edge may bring in: the packet types an edge carries, of the watched share.
/// No voice, no pongs, no other share.
pub trait FromShare: Sized {
    fn of_share(self, sharer: u32) -> Option<Self>;
}

/// Video records: 0x13 and 0x14.
impl FromShare for Vec<Vec<u8>> {
    fn of_share(mut self, sharer: u32) -> Option<Self> {
        self.retain(|record| sent_by(record, &[0x13, 0x14], sharer));
        (!self.is_empty()).then_some(self)
    }
}

/// Datagrams: screen audio, 0x15.
impl FromShare for Bytes {
    fn of_share(self, sharer: u32) -> Option<Self> {
        sent_by(&self, &[0x15], sharer).then_some(self)
    }
}

/// Whether a packet is one of `types` from `sharer`: its session id is bytes 1..5, as in
/// every media header.
fn sent_by(packet: &[u8], types: &[u8], sharer: u32) -> bool {
    sharer != 0
        && packet.len() >= 5
        && types.contains(&packet[0])
        && u32::from_be_bytes([packet[1], packet[2], packet[3], packet[4]]) == sharer
}

/// The relay's next item or an edge's, whichever comes first, so a receiver task reads
/// both as one. `None` only when the relay's input ends; an edge task that has gone just
/// stops adding to it.
///
/// Cancel-safe, so a receiver may race it against its own timers, because both reads
/// are: a datagram is taken off wtransport's queue and returned in the same poll,
/// `VideoIn` reads its frame streams on a task of its own and hands their records over
/// through a queue, and [`EdgeIn::next`] awaits nothing once it holds an item.
pub async fn merged<T: FromShare>(
    core: impl Future<Output = Option<T>>,
    edge: &mut EdgeIn<T>,
) -> Option<T> {
    tokio::select! {
        item = core => item,
        Some(item) = edge.next() => Some(item),
    }
}

/// Where a link puts what its edge sends, each item tagged with its generation.
#[derive(Clone)]
pub struct Outlets {
    pub(crate) video: mpsc::Sender<(u32, Vec<Vec<u8>>)>,
    pub(crate) datagrams: mpsc::Sender<(u32, Bytes)>,
}

/// The edge task's ends of the edge media and the receivers', made together.
pub struct Pipes {
    pub out: Outlets,
    /// The generation of the link in force, which only the edge task moves.
    pub gen: Arc<AtomicU32>,
    pub video_in: EdgeIn<Vec<Vec<u8>>>,
    pub datagrams_in: EdgeIn<Bytes>,
}

impl Pipes {
    /// `watching`: the share being watched (0: none), the only one taken from an edge.
    pub fn new(watching: Arc<AtomicU32>) -> Self {
        let gen = Arc::new(AtomicU32::new(0));
        // As deep as the relay's own lanes: a frame's records, and a burst of screen audio
        let (video, video_rx) = mpsc::channel(64);
        let (datagrams, datagrams_rx) = mpsc::channel(256);
        Self {
            out: Outlets { video, datagrams },
            video_in: EdgeIn {
                rx: video_rx,
                gen: gen.clone(),
                watching: watching.clone(),
            },
            datagrams_in: EdgeIn {
                rx: datagrams_rx,
                gen: gen.clone(),
                watching,
            },
            gen,
        }
    }
}

// ── The rules, with the clock passed in ──────────────────────────────────

/// What the rules ask of the task, in order.
#[derive(Debug, PartialEq)]
enum Do {
    /// Dial `view` for the share of `sharer`.
    Connect { sharer: u32, view: EdgeView },
    /// Tell the relay the edge of `placement` failed us.
    Fail {
        sharer: u32,
        placement: u64,
        host: String,
    },
    /// End the link in force, if there is one. Its media still queued is dropped.
    Drop,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    /// For the connect spacing: dialled once [`CONNECT_SPACING_MS`] have passed.
    Waiting,
    /// Dialling, or the hello not answered yet.
    Connecting,
    /// The edge said `Ready` at `since`.
    Ready { since: u64 },
    /// The edge ended the link at `at`, and the relay has not spoken since.
    Ended { at: u64 },
    /// No link: the relay was told, and its answer is awaited.
    Failed,
}

/// The `WatchAt` in force.
struct Want {
    sharer: u32,
    placement: u64,
    view: EdgeView,
    phase: Phase,
    /// The last `EdgeFailed` about it.
    failed_at: Option<u64>,
}

/// One connection's edge rules: what each word of the relay's, each turn of a link and
/// each tick asks for.
struct Rules {
    tunnel: bool,
    want: Option<Want>,
    last_connect: Option<u64>,
}

impl Rules {
    fn new(tunnel: bool) -> Self {
        Self {
            tunnel,
            want: None,
            last_connect: None,
        }
    }

    fn spaced(&self, now: u64) -> bool {
        self.last_connect
            .is_none_or(|at| now.saturating_sub(at) >= CONNECT_SPACING_MS)
    }

    /// A `WatchAt` with an edge. Whatever came before ends here; a view not to dial, or
    /// a session on the TCP fallback, is reported at once.
    fn open(&mut self, now: u64, sharer: u32, placement: u64, view: EdgeView) -> Vec<Do> {
        let mut todo = vec![Do::Drop];
        let phase = if self.tunnel || !valid_edge_view(&view) {
            todo.push(Do::Fail {
                sharer,
                placement,
                host: view.host.clone(),
            });
            Phase::Failed
        } else if self.spaced(now) {
            self.last_connect = Some(now);
            todo.push(Do::Connect {
                sharer,
                view: view.clone(),
            });
            Phase::Connecting
        } else {
            Phase::Waiting
        };
        let failed_at = (phase == Phase::Failed).then_some(now);
        self.want = Some(Want {
            sharer,
            placement,
            view,
            phase,
            failed_at,
        });
        todo
    }

    /// The share comes over the session again, or is not watched.
    fn close(&mut self) -> Vec<Do> {
        match self.want.take() {
            Some(_) => vec![Do::Drop],
            None => Vec::new(),
        }
    }

    /// The edge took the ticket.
    fn ready(&mut self, now: u64) {
        if let Some(want) = self.want.as_mut().filter(|w| w.phase == Phase::Connecting) {
            want.phase = Phase::Ready { since: now };
        }
    }

    /// The link in force went down by itself: before `Ready` that is a failed edge,
    /// after it the relay usually speaks first.
    fn down(&mut self, now: u64) -> Vec<Do> {
        let Some(want) = self.want.as_mut() else {
            return Vec::new();
        };
        match want.phase {
            Phase::Connecting => {
                want.phase = Phase::Failed;
                want.failed_at = Some(now);
                vec![Do::Fail {
                    sharer: want.sharer,
                    placement: want.placement,
                    host: want.view.host.clone(),
                }]
            }
            Phase::Ready { .. } => {
                want.phase = Phase::Ended { at: now };
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// The timers. `good_frame`: the last whole, decrypted frame of the watched share;
    /// `watching`: the share watched now, which ends the link when it is another or none.
    fn tick(&mut self, now: u64, good_frame: u64, watching: u32) -> Vec<Do> {
        if self.want.as_ref().is_some_and(|w| w.sharer != watching) {
            return self.close();
        }
        let spaced = self.spaced(now);
        let Some(want) = self.want.as_mut() else {
            return Vec::new();
        };
        // At most one EdgeFailed per EDGE_SILENT_MS per WatchAt
        let may_fail = want
            .failed_at
            .is_none_or(|at| now.saturating_sub(at) >= EDGE_SILENT_MS);
        let fail = match want.phase {
            Phase::Waiting if spaced => {
                want.phase = Phase::Connecting;
                self.last_connect = Some(now);
                return vec![Do::Connect {
                    sharer: want.sharer,
                    view: want.view.clone(),
                }];
            }
            Phase::Ready { since } => edge_failed_due(now, since, good_frame, want.failed_at),
            Phase::Ended { at } if now.saturating_sub(at) >= ENDED_GRACE_MS && may_fail => {
                want.phase = Phase::Failed;
                true
            }
            Phase::Failed => may_fail,
            _ => false,
        };
        if !fail {
            return Vec::new();
        }
        want.failed_at = Some(now);
        vec![Do::Fail {
            sharer: want.sharer,
            placement: want.placement,
            host: want.view.host.clone(),
        }]
    }
}

// ── The task ─────────────────────────────────────────────────────────────

/// What the edge task works with.
pub struct Ctx {
    /// The session runs over the TCP fallback, where UDP to an edge would not get
    /// through either: every placement is reported at once. The relay never places such
    /// a session; this is the backstop.
    pub tunnel: bool,
    /// For `EdgeFailed`.
    pub tcp_tx: ControlTx,
    pub out: Outlets,
    pub gen: Arc<AtomicU32>,
    /// The share being watched (0: none), as the receivers read it.
    pub watching: Arc<AtomicU32>,
    /// When the video receiver last put a whole, decrypted frame of the watched share
    /// together ([`now_ms`]).
    pub last_good_frame_ms: Arc<AtomicU64>,
    pub emit: Emit,
}

/// The `edge-view` event, for the log and the lanes: sharer, host and `"connecting"`,
/// `"ready"`, `"failed"` or `"closed"`.
pub type Emit = Box<dyn Fn(u32, &str, &str) + Send + Sync>;

/// How a link's task reports back, with its generation.
enum Event {
    Ready,
    Down { why: String },
}

/// The link in force. Dropping it ends its task, and with it the connection.
struct Link {
    gen: u32,
    sharer: u32,
    host: String,
    task: JoinHandle<()>,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// An edge connection, closed however it goes: a link's task aborted at any await, or
/// the whole session torn down. wtransport keeps a driver task of its own on the
/// connection, so a dropped handle alone would leave it up until its idle timeout.
struct Dialled(Quic);

impl Drop for Dialled {
    fn drop(&mut self) {
        self.0.connection.close(VarInt::from_u32(0), b"");
    }
}

/// One connection's edge task: runs until the control reader is gone.
pub async fn run(mut cmds: mpsc::Receiver<EdgeCmd>, ctx: Ctx) {
    let mut rules = Rules::new(ctx.tunnel);
    let (events_tx, mut events) = mpsc::channel::<(u32, Event)>(8);
    let mut link: Option<Link> = None;
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let todo = tokio::select! {
            cmd = cmds.recv() => match cmd {
                Some(EdgeCmd::Open { sharer, placement, view }) => {
                    rules.open(now_ms(), sharer, placement, view)
                }
                Some(EdgeCmd::Close) => rules.close(),
                None => break,
            },
            Some((gen, event)) = events.recv() => {
                // A link dropped since says nothing any more
                if link.as_ref().is_none_or(|l| l.gen != gen) {
                    continue;
                }
                match event {
                    Event::Ready => {
                        if let Some(l) = &link {
                            info!(sharer = l.sharer, host = %shown(&l.host), "watching from an edge");
                            (ctx.emit)(l.sharer, &l.host, "ready");
                        }
                        rules.ready(now_ms());
                        Vec::new()
                    }
                    Event::Down { why } => {
                        if let Some(l) = link.take() {
                            info!(sharer = l.sharer, host = %shown(&l.host), "edge link down: {why}");
                            (ctx.emit)(l.sharer, &l.host, "closed");
                        }
                        rules.down(now_ms())
                    }
                }
            },
            _ = tick.tick() => rules.tick(
                now_ms(),
                ctx.last_good_frame_ms.load(Ordering::Relaxed),
                ctx.watching.load(Ordering::Relaxed),
            ),
        };
        for step in todo {
            match step {
                Do::Connect { sharer, view } => {
                    let gen = ctx.gen.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
                    info!(sharer, host = %shown(&view.host), port = view.port, "connecting to an edge");
                    (ctx.emit)(sharer, &view.host, "connecting");
                    let host = view.host.clone();
                    let task =
                        tokio::spawn(link_task(gen, view, ctx.out.clone(), events_tx.clone()));
                    link = Some(Link {
                        gen,
                        sharer,
                        host,
                        task,
                    });
                }
                Do::Fail {
                    sharer,
                    placement,
                    host,
                } => {
                    warn!(sharer, placement, host = %shown(&host), "the edge failed us, asking the relay for another place");
                    let _ = ctx.tcp_tx.send(&ClientMessage::EdgeFailed {
                        sharer_user_id: sharer,
                        placement,
                    });
                    (ctx.emit)(sharer, &host, "failed");
                }
                Do::Drop => {
                    // Before anything new: what the old link queued is void from here
                    ctx.gen.fetch_add(1, Ordering::AcqRel);
                    if let Some(l) = link.take() {
                        info!(sharer = l.sharer, host = %shown(&l.host), "edge link closed");
                        (ctx.emit)(l.sharer, &l.host, "closed");
                    }
                }
            }
        }
    }
}

/// One edge link: dial, hello, then carry its media until it ends, and say how it went.
async fn link_task(gen: u32, view: EdgeView, out: Outlets, events: mpsc::Sender<(u32, Event)>) {
    let why = match dial(&view).await {
        Err(why) => why,
        Ok((edge, send, recv)) => {
            let _ = events.send((gen, Event::Ready)).await;
            let why = carry(&edge.0.connection, recv, &out, gen).await;
            // Held until here: the edge may read our half's end as the viewer leaving
            drop(send);
            why
        }
    };
    let _ = events.send((gen, Event::Down { why })).await;
}

/// The connect and the hello, each within its own 5 s.
async fn dial(view: &EdgeView) -> Result<(Dialled, SendStream, RecvStream), String> {
    let edge = Dialled(transport::connect_edge(&view.host, view.port, &view.cert_hashes).await?);
    let hello = pool::encode_viewer_msg(&ViewerMsg::Hello {
        ticket: view.ticket.clone(),
    })
    .map_err(|e| format!("could not write the hello: {e}"))?;
    let connection = &edge.0.connection;
    let (send, recv) = tokio::time::timeout(READY_TIMEOUT, async {
        let opening = connection
            .open_bi()
            .await
            .map_err(|e| format!("no hello stream: {e}"))?;
        let (mut send, mut recv) = opening.await.map_err(|e| format!("no hello stream: {e}"))?;
        send.write_all(&hello)
            .await
            .map_err(|e| format!("the hello did not go out: {e}"))?;
        match read_view_msg(&mut recv).await? {
            EdgeViewMsg::Ready => Ok((send, recv)),
            EdgeViewMsg::Ended { reason } => {
                Err(format!("the edge refused the ticket ({})", shown(&reason)))
            }
        }
    })
    .await
    .map_err(|_| "no Ready from the edge within 5 s".to_string())??;
    Ok((edge, send, recv))
}

/// Forward what the edge sends until the link ends: video records in order (a full
/// queue holds the edge back, as it would hold the relay), screen audio as it comes (a
/// full queue drops it, as UDP would), and the edge's own `Ended`. Says why it ended.
async fn carry(connection: &Connection, mut hello: RecvStream, out: &Outlets, gen: u32) -> String {
    let video = async {
        let mut input = VideoIn::quic(connection.clone());
        while let Some(records) = input.next().await {
            if !records.is_empty() && out.video.send((gen, records)).await.is_err() {
                return "the session is gone".to_string();
            }
        }
        "its video streams ended".to_string()
    };
    let datagrams = async {
        loop {
            match connection.receive_datagram().await {
                Ok(datagram) => {
                    let _ = out.datagrams.try_send((gen, datagram.payload()));
                }
                Err(e) => return format!("the connection closed ({e})"),
            }
        }
    };
    let ended = async {
        loop {
            match read_view_msg(&mut hello).await {
                Ok(EdgeViewMsg::Ended { reason }) => {
                    return format!("the edge ended it ({})", shown(&reason))
                }
                Ok(EdgeViewMsg::Ready) => {}
                Err(e) => return e,
            }
        }
    };
    tokio::select! {
        why = video => why,
        why = datagrams => why,
        why = ended => why,
    }
}

/// One `EdgeViewMsg` off the hello stream: a big-endian u32 length, then postcard.
async fn read_view_msg(recv: &mut RecvStream) -> Result<EdgeViewMsg, String> {
    let closed = |_| "the edge closed the hello stream".to_string();
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await.map_err(closed)?;
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_POOL_FRAME {
        return Err(format!("the edge sent a {len}-byte answer"));
    }
    let mut payload = vec![0u8; len];
    recv.read_exact(&mut payload).await.map_err(closed)?;
    pool::decode_edge_view_msg(&payload)
        .map_err(|e| format!("the edge's answer does not read: {e}"))
}

/// What a relay or an edge named, fit for a log line: printable and short.
fn shown(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(64).collect()
}

#[cfg(test)]
mod tests;
