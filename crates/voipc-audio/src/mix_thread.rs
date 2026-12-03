//! The voice mixer's own thread (1.15.0, T1.3).
//!
//! Until 1.14 the mix loop was a task on the app's shared tokio runtime,
//! woken by the device callback through a `Notify`, and the receive path
//! waited on the same lock the mixer held across every lane's decode. A
//! runtime whose workers were busy delayed the mixer, and the playback
//! cushion was all that covered it (FA-1 F5/H6). Here the loop runs on a
//! thread of its own:
//! - woken by the device callback ([`MixWake::notify`]: an unpark, no lock,
//!   no allocation on the audio thread);
//! - at raised priority where the OS allows it ([`raise_priority`]);
//! - with the playback device opened and closed on a second thread, so a
//!   slow open (a Bluetooth headset, a USB device waking up) or the close's
//!   fade never stops the mix;
//! - fed by the receive path through a hand-over queue ([`handover`]) that
//!   the host drains before each frame: the receive path never waits on a
//!   lock the mixer holds across a decode, and every packet keeps its
//!   arrival time for the jitter buffer ([`ArrivalClock`]).
//!
//! What a frame sounds like is the host's ([`MixHost`]): the app mixes its
//! lanes with placement, effects and volumes; the stress harness
//! (`examples/mix_stress.rs`) sums them. The loop's arithmetic (the cushion,
//! the limiter, the resampling, the echo hand-over) is [`Playout`]'s, as
//! before; the voice bench drives that in virtual time.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, OnceLock};
use std::thread::{JoinHandle, Thread};
use std::time::{Duration, Instant};

use tracing::{info, warn};

use crate::clock::Clock;
use crate::voice_mix::{wake, Playout, Wake, MAX_FILL_FRAMES, MIN_FILL_FRAMES, WAKE_TIMEOUT};

/// One 20 ms frame of interleaved stereo at 48 kHz.
const FRAME_STEREO: usize = voipc_protocol::voice::OPUS_FRAME_SIZE * 2;
/// Least time between two attempts to open the playback device.
const RESTART_THROTTLE: Duration = Duration::from_secs(1);

/// How the playback device (and the mix thread's helpers) wake the mix
/// thread.
pub struct MixWake {
    thread: OnceLock<Thread>,
    stop: AtomicBool,
    base: Instant,
    /// The first device callback the mix thread has not seen yet: ns after
    /// `base`, plus one; 0 once the mix thread has read it. The first, not
    /// the last: a mixer that sleeps through several callbacks is late by
    /// all of them.
    stamp: AtomicU64,
}

impl MixWake {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            thread: OnceLock::new(),
            stop: AtomicBool::new(false),
            base: Instant::now(),
            stamp: AtomicU64::new(0),
        })
    }

    /// The device took a buffer: wake the mix thread. Called on the audio
    /// thread, so no lock and no allocation: a clock read, one atomic
    /// compare-exchange and, if the mix thread sleeps, one futex wake.
    pub fn notify(&self) {
        let ns = self.base.elapsed().as_nanos() as u64;
        let _ = self.stamp.compare_exchange(
            0,
            ns.saturating_add(1),
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
        self.wake();
    }

    fn wake(&self) {
        if let Some(t) = self.thread.get() {
            t.unpark();
        }
    }

    /// Whether the device has called back since the last read.
    fn called_back(&self) -> bool {
        self.stamp.load(Ordering::Relaxed) != 0
    }

    /// How long ago the first callback since the last read came, if any.
    fn take_since_notify(&self) -> Option<Duration> {
        let ns = self.stamp.swap(0, Ordering::Relaxed);
        (ns != 0).then(|| {
            self.base
                .elapsed()
                .saturating_sub(Duration::from_nanos(ns - 1))
        })
    }

    /// Ask the mix thread to end (it closes its stream on the way out).
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.wake();
    }

    /// Whether [`MixWake::stop`] was called.
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

// ── Hand-over from the receive path ──────────────────────────────────────

/// What the receive path hands the mixer, in arrival order.
#[derive(Debug)]
pub enum Inbound {
    /// A voice packet (decrypted Opus) of the lane `key`.
    Voice {
        key: u32,
        sequence: u32,
        opus: Vec<u8>,
    },
    /// A screen-share audio packet (decrypted Opus) of the lane `key`.
    Screen {
        key: u32,
        sequence: u32,
        opus: Vec<u8>,
    },
    /// The talker of lane `key` ended a phrase; its next one starts at
    /// `next` (0: not said, a 1.14 sender).
    Eot { key: u32, next: u32 },
}

/// One item and when the receive path had it.
#[derive(Debug)]
pub struct Arrival {
    pub at: Instant,
    pub item: Inbound,
}

/// Most items waiting for the mixer. It drains them before every frame (at
/// least every 20 ms while it runs), so this is about four seconds of
/// twenty talkers: only a mixer that stopped fills it, and then the newest
/// packets are dropped, as a full jitter buffer would.
pub const HANDOVER_CAP: usize = 4096;

/// The receive path's end of the hand-over.
#[derive(Clone)]
pub struct HandoverTx(mpsc::SyncSender<Arrival>);

/// The mixer's end of the hand-over.
pub struct HandoverRx(mpsc::Receiver<Arrival>);

/// A hand-over queue from the receive path to the mixer: lock-free on both
/// ends, bounded at [`HANDOVER_CAP`].
pub fn handover() -> (HandoverTx, HandoverRx) {
    let (tx, rx) = mpsc::sync_channel(HANDOVER_CAP);
    (HandoverTx(tx), HandoverRx(rx))
}

impl HandoverTx {
    /// Hand one item over, stamped with its arrival now. Never blocks:
    /// returns false (and drops the item) when the queue is full or the
    /// mixer is gone.
    pub fn send(&self, item: Inbound) -> bool {
        self.0
            .try_send(Arrival {
                at: Instant::now(),
                item,
            })
            .is_ok()
    }
}

impl HandoverRx {
    /// The next item waiting, if any.
    pub fn try_recv(&self) -> Option<Arrival> {
        self.0.try_recv().ok()
    }
}

/// The lanes' clock in a mixer fed through [`handover`]: the wall clock,
/// except while a handed-over item is applied, when it reads that item's
/// arrival time. The jitter buffer stamps what it learns at a push (a late
/// packet's grow cooldown, a lane's last activity) with the time the packet
/// arrived, as when the receive path pushed it itself, not with the time
/// the mixer got round to it.
#[derive(Clone, Debug)]
pub struct ArrivalClock {
    base: Instant,
    /// ns after `base` plus one while an item is applied; 0 otherwise.
    at: Arc<AtomicU64>,
}

impl ArrivalClock {
    pub fn new() -> Self {
        Self {
            base: Instant::now(),
            at: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Run `f` with the clock reading `t` (never before this clock's start).
    pub fn at<R>(&self, t: Instant, f: impl FnOnce() -> R) -> R {
        let ns = t.saturating_duration_since(self.base).as_nanos() as u64;
        self.at.store(ns.saturating_add(1), Ordering::Relaxed);
        let r = f();
        self.at.store(0, Ordering::Relaxed);
        r
    }
}

impl Default for ArrivalClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for ArrivalClock {
    fn now(&self) -> Instant {
        match self.at.load(Ordering::Relaxed) {
            0 => Instant::now(),
            n => self.base + Duration::from_nanos(n - 1),
        }
    }
}

// ── The host and the loop ────────────────────────────────────────────────

/// What the mix thread asks of whoever runs it (the app, the stress
/// harness). Everything here runs on the mix thread.
pub trait MixHost: Send + 'static {
    /// Whether this connection should be heard now. Read once per frame: a
    /// stream is opened for it, and closed a full cushion after it ends.
    fn wanted(&mut self) -> bool;

    /// Mix the next 20 ms into `stereo` (48 kHz interleaved stereo, zeroed),
    /// after taking what the receive path handed over. `wanted` is what
    /// [`MixHost::wanted`] just said: false means fade to silence.
    fn mix(&mut self, stereo: &mut [f32], wanted: bool);

    /// Exactly what is about to play (after the limiter), and how much is
    /// still queued for the device ahead of it, in 48 kHz samples per
    /// channel: the echo canceller's reference. Only while a stream is open.
    fn played(&mut self, _stereo: &[f32], _queued: usize) {}

    /// A playback stream opened at `rate`.
    fn opened(&mut self, _rate: u32) {}

    /// Opening the playback stream failed; the loop tries again, at most
    /// once a second.
    fn open_failed(&mut self, _error: &anyhow::Error) {}

    /// The device called back and the mix thread woke `late` after the
    /// first callback it had not seen yet.
    fn woke(&mut self, _late: Duration) {}

    /// The device came up short this many times in the last statistics
    /// window (never expected: it is the crack people hear).
    fn underruns(&mut self, _gaps: u32) {}
}

/// How a [`MixThread`] runs.
#[derive(Clone, Copy, Debug)]
pub struct MixOptions {
    /// Raise the thread's priority ([`raise_priority`]).
    pub raise_priority: bool,
    /// The least cushion in frames: [`MIN_FILL_FRAMES`]. Only measurements
    /// change it.
    pub min_fill: usize,
}

impl Default for MixOptions {
    fn default() -> Self {
        Self {
            raise_priority: true,
            min_fill: MIN_FILL_FRAMES,
        }
    }
}

/// The running mix thread. Dropping it asks the thread to stop without
/// waiting for it; the thread closes its playback stream on its way out.
pub struct MixThread {
    wake: Arc<MixWake>,
    join: Option<JoinHandle<()>>,
}

/// What the mix thread asks its device thread.
enum DeviceAsk {
    /// Close what is open, then open the device again.
    Open,
    /// Close what is open.
    Close,
}

/// What the device thread answers to [`DeviceAsk::Open`].
enum DeviceReply {
    Opened {
        producer: ringbuf::HeapProd<f32>,
        rate: u32,
    },
    Failed(anyhow::Error),
}

impl MixThread {
    /// Start the mix thread `name` for `host`. `open` opens the playback
    /// device (`start_playback` in the app) and runs on the device thread,
    /// never on the mix thread: what it returns besides the ring and the
    /// rate is held there, and dropped there, until the stream is closed.
    /// `restart` is the stream's error flag: set, the loop opens the device
    /// again.
    pub fn spawn<H, O, S>(
        name: &str,
        host: H,
        open: O,
        restart: Arc<AtomicBool>,
        options: MixOptions,
    ) -> std::io::Result<Self>
    where
        H: MixHost,
        O: FnMut(&Arc<MixWake>) -> anyhow::Result<(S, ringbuf::HeapProd<f32>, u32)>
            + Send
            + 'static,
        S: 'static,
    {
        let wake = MixWake::new();
        let (ask_tx, ask_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let device = std::thread::Builder::new()
            .name(format!("{name}-device"))
            .spawn({
                let wake = wake.clone();
                move || device_thread(open, ask_rx, reply_tx, wake)
            })?;
        let join = std::thread::Builder::new().name(name.into()).spawn({
            let wake = wake.clone();
            move || {
                let _ = wake.thread.set(std::thread::current());
                // Held to the thread's end (Windows reverts MMCSS on drop)
                let priority = options.raise_priority.then(raise_priority);
                if let Some(p) = &priority {
                    info!(priority = ?p.got(), "voice mixer thread started");
                }
                let mut driver = Driver {
                    host,
                    wake,
                    restart,
                    ask: ask_tx,
                    replies: reply_rx,
                    playout: Playout::new(),
                    producer: None,
                    opening: false,
                    last_attempt: None,
                    idle_frames: 0,
                    heard: Instant::now(),
                    clock_frames: 0,
                    stereo: vec![0.0; FRAME_STEREO],
                };
                driver.playout.set_min_fill(options.min_fill);
                driver.run();
                // The device thread closes the stream once its asks end
                drop(driver);
                let _ = device.join();
            }
        })?;
        Ok(Self {
            wake,
            join: Some(join),
        })
    }

    /// The thread's wake (what a device callback notifies).
    pub fn wake(&self) -> &Arc<MixWake> {
        &self.wake
    }

    /// Stop the thread and wait until it and its device thread have ended
    /// (the stream closed).
    pub fn join(mut self) {
        self.wake.stop();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for MixThread {
    fn drop(&mut self) {
        self.wake.stop();
    }
}

/// Opens and closes the playback device for the mix thread, and holds the
/// stream in between: the stream is made and dropped on this one thread (a
/// close fades out for up to 120 ms, an open can take far longer).
fn device_thread<O, S>(
    mut open: O,
    asks: mpsc::Receiver<DeviceAsk>,
    replies: mpsc::Sender<DeviceReply>,
    wake: Arc<MixWake>,
) where
    O: FnMut(&Arc<MixWake>) -> anyhow::Result<(S, ringbuf::HeapProd<f32>, u32)>,
{
    let mut stream: Option<S> = None;
    while let Ok(ask) = asks.recv() {
        // Drop the old stream before opening the device again
        stream = None;
        if let DeviceAsk::Open = ask {
            let reply = match open(&wake) {
                Ok((s, producer, rate)) => {
                    stream = Some(s);
                    DeviceReply::Opened { producer, rate }
                }
                Err(e) => DeviceReply::Failed(e),
            };
            if replies.send(reply).is_err() {
                break;
            }
            wake.wake();
        }
    }
    drop(stream);
}

/// The mix loop's state.
struct Driver<H: MixHost> {
    host: H,
    wake: Arc<MixWake>,
    restart: Arc<AtomicBool>,
    ask: mpsc::Sender<DeviceAsk>,
    replies: mpsc::Receiver<DeviceReply>,
    playout: Playout,
    producer: Option<ringbuf::HeapProd<f32>>,
    /// An open was asked for and not answered yet.
    opening: bool,
    last_attempt: Option<Instant>,
    /// Frames mixed since this connection stopped being heard.
    idle_frames: usize,
    /// When the device last called back (or its stream opened), and the
    /// frames mixed on the clock since, while it is silent and the loop no
    /// longer waits on it ([`Driver::clock_frame_due`]).
    heard: Instant,
    clock_frames: u32,
    stereo: Vec<f32>,
}

/// How a wait for room in the ring ended.
enum Waited {
    /// Mix the next frame.
    Mix,
    /// A stream just arrived: look again before mixing.
    Again,
    /// The thread is asked to end.
    Stop,
}

impl<H: MixHost> Driver<H> {
    fn run(&mut self) {
        while !self.wake.stopped() {
            self.take_replies();
            let wanted = self.host.wanted();
            if wanted {
                self.idle_frames = 0;
                if self.producer.is_none() && !self.opening {
                    self.restart.store(true, Ordering::Relaxed);
                }
            } else if self.producer.is_some() {
                // Played out rather than cut: what is still in the ring is
                // the tail of the call, or the test's own fade, and dropping
                // the stream under it clicks. A full cushion later the ring
                // holds only what was mixed after.
                self.idle_frames += 1;
                if self.idle_frames > MAX_FILL_FRAMES {
                    self.producer = None;
                    let _ = self.ask.send(DeviceAsk::Close);
                    // Rejoining a moment from now must not wait out the throttle
                    self.last_attempt = None;
                    info!("playback stream closed: no voice on this connection");
                }
            }

            // Only the stream the voice plays on reads the device's
            // statistics: they are process-wide, and a read resets them.
            if wanted && self.producer.is_some() && self.playout.stats_due() {
                let gaps = self.playout.roll_stats();
                if gaps > 0 {
                    // Never expected: the cushion is sized off this same
                    // device's own callbacks. If this fires, it is the crack
                    // people hear.
                    warn!("playback underruns in the last second: {}", gaps);
                    self.host.underruns(gaps);
                }
            }

            match self.wait(wanted) {
                Waited::Mix => {}
                Waited::Again => continue,
                Waited::Stop => return,
            }

            // Open the device for voice, or again after it died or was
            // switched. Never for a connection nobody is listening to. The
            // open runs on the device thread; until it answers, the loop
            // keeps its 20 ms clock so the lanes still drain.
            if wanted && self.restart_due() && self.restart.swap(false, Ordering::Relaxed) {
                self.last_attempt = Some(Instant::now());
                self.producer = None;
                if self.ask.send(DeviceAsk::Open).is_ok() {
                    self.opening = true;
                }
            }

            self.stereo.fill(0.0);
            self.host.mix(&mut self.stereo, wanted);
            // A quiet frame is still pushed. The ring is what the device eats
            // from, so letting it run dry between talk bursts throws the
            // cushion away and re-rolls the underrun phase at every burst
            // start — and in this pull model an unfed ring never reports
            // room. The limiter runs on quiet frames too, so its release
            // carries on between bursts. After it, and only while a stream
            // is open, the host gets exactly what plays (the echo
            // canceller's reference), and the frame goes into the ring.
            let host = &mut self.host;
            let _ = self.playout.finish_frame(
                &mut self.stereo,
                self.producer.as_mut(),
                |played, queued| host.played(played, queued),
            );
        }
    }

    /// What the device thread answered: a stream (returns true) or why not.
    fn take_replies(&mut self) -> bool {
        let mut opened = false;
        while let Ok(reply) = self.replies.try_recv() {
            self.opening = false;
            match reply {
                DeviceReply::Opened { producer, rate } => {
                    // The rate, its resamplers, and a fresh statistics
                    // window: the old device's appetite says nothing about
                    // the new one
                    self.playout.stream_opened(rate);
                    self.producer = Some(producer);
                    self.heard = Instant::now();
                    self.clock_frames = 0;
                    self.host.opened(rate);
                    opened = true;
                }
                DeviceReply::Failed(e) => {
                    self.host.open_failed(&e);
                    self.restart.store(true, Ordering::Relaxed);
                }
            }
        }
        opened
    }

    /// Whether an open may be asked for now: none in flight, and the last
    /// one at least [`RESTART_THROTTLE`] ago.
    fn restart_due(&self) -> bool {
        !self.opening
            && self
                .last_attempt
                .is_none_or(|t| t.elapsed() >= RESTART_THROTTLE)
    }

    /// Whether to mix a frame on the 20 ms clock although the ring is at its
    /// cushion: the device has stopped calling back (nothing for twice its
    /// biggest callback, and at least 40 ms) and the loop no longer waits on
    /// it, because its stream died and the reopen is still throttled, or
    /// because nobody listens here any more and the stream is closing. The
    /// frames are counted from when the device was last heard, so the lanes
    /// are drained as if the clock had run from then on (the jitter buffers
    /// keep no backlog from the wait), and its end of transmission, its
    /// meters and the close countdown go on. A device that calls back again
    /// paces the loop again at once, and one that is merely slow is never
    /// silent this long, so a live stream is never fed past its cushion.
    fn clock_frame_due(&mut self, wanted: bool) -> bool {
        // A callback not read yet: the device is alive (the loop was busy
        // mixing, not waiting)
        if (wanted && !self.restart.load(Ordering::Relaxed)) || self.wake.called_back() {
            return false;
        }
        let silent = self.heard.elapsed();
        if silent < (self.playout.biggest_callback() * 2).max(WAKE_TIMEOUT * 2) {
            return false;
        }
        let owed = (silent.as_nanos() / WAKE_TIMEOUT.as_nanos()).min(u32::MAX as u128) as u32;
        if self.clock_frames < owed {
            self.clock_frames += 1;
            true
        } else {
            false
        }
    }

    /// Wait until the device has taken enough for another frame to fit
    /// under the cushion, which is read again at every wake (it learns the
    /// device's callback size as it happens). With no device, keep a 20 ms
    /// clock so the lanes still drain and a restart is still looked at.
    fn wait(&mut self, wanted: bool) -> Waited {
        loop {
            let cushion = self.playout.cushion();
            match wake(self.producer.as_ref(), cushion) {
                Wake::Mix => return Waited::Mix,
                Wake::Tick(tick) => {
                    // The whole tick: an early wake must not mix early, or
                    // the lanes would be drained faster than they fill
                    let until = Instant::now() + tick;
                    loop {
                        let left = until.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            return Waited::Mix;
                        }
                        std::thread::park_timeout(left);
                        if self.wake.stopped() {
                            return Waited::Stop;
                        }
                        if self.take_replies() {
                            return Waited::Again;
                        }
                    }
                }
                Wake::Device(timeout) => {
                    if self.clock_frame_due(wanted) {
                        return Waited::Mix;
                    }
                    std::thread::park_timeout(timeout);
                    if let Some(late) = self.wake.take_since_notify() {
                        self.host.woke(late);
                        self.heard = Instant::now();
                        self.clock_frames = 0;
                    }
                }
            }
            if self.wake.stopped() {
                return Waited::Stop;
            }
            // The device is gone or switched: stop waiting on its callbacks,
            // once the loop will act on it (an open may be asked for, and
            // somebody listens); until then they still pace it
            if wanted && self.restart.load(Ordering::Relaxed) && self.restart_due() {
                return Waited::Mix;
            }
        }
    }
}

// ── Priority ─────────────────────────────────────────────────────────────

/// What [`raise_priority`] got for the calling thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    /// Real-time round-robin at this priority (Linux, when the user's limits
    /// allow it: `ulimit -r`, or a realtime group).
    RealTime(i32),
    /// This nice value (Linux without real-time rights; Android, where
    /// -19 is the platform's urgent-audio priority).
    Nice(i32),
    /// Registered with MMCSS as "Pro Audio" (Windows).
    ProAudio,
    /// `THREAD_PRIORITY_TIME_CRITICAL` (Windows, MMCSS unavailable).
    TimeCritical,
    /// Not raised: refused, or no way here.
    Unchanged,
}

/// The raised priority of the calling thread, undone (where that needs
/// doing) when dropped on that same thread.
pub struct PriorityGuard {
    got: Priority,
    #[cfg(windows)]
    mmcss: Option<windows::Win32::Foundation::HANDLE>,
}

impl PriorityGuard {
    /// What the thread got.
    pub fn got(&self) -> Priority {
        self.got
    }
}

#[cfg(windows)]
impl Drop for PriorityGuard {
    fn drop(&mut self) {
        if let Some(h) = self.mmcss.take() {
            // SAFETY: `h` came from AvSetMmThreadCharacteristicsW on this
            // thread (the guard is not Send), and is reverted once.
            let _ =
                unsafe { windows::Win32::System::Threading::AvRevertMmThreadCharacteristics(h) };
        }
    }
}

/// Real-time round-robin priority asked for on Linux: low among real-time
/// threads (PipeWire's and JACK's data threads run above it), above every
/// normal one.
#[cfg(target_os = "linux")]
const RT_PRIORITY: i32 = 8;

/// Raise the calling thread's scheduling priority for audio work, as far as
/// the OS lets an unprivileged app (plain OS calls, nothing installed):
/// Linux: real-time round-robin ([`RT_PRIORITY`], or the user's limit), else
/// nice -10 (or the user's limit); Android: nice -19 (urgent audio), else
/// -16 (audio); Windows: MMCSS "Pro Audio", else time-critical. The mix
/// loop blocks every frame, so a raised priority cannot starve anything.
pub fn raise_priority() -> PriorityGuard {
    #[cfg(target_os = "linux")]
    {
        PriorityGuard { got: raise_linux() }
    }
    #[cfg(target_os = "android")]
    {
        PriorityGuard {
            got: raise_nice(&[-19, -16]),
        }
    }
    #[cfg(windows)]
    {
        raise_windows()
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", windows)))]
    {
        PriorityGuard {
            got: Priority::Unchanged,
        }
    }
}

#[cfg(target_os = "linux")]
fn raise_linux() -> Priority {
    // SAFETY: getrlimit and pthread_setschedparam on the calling thread,
    // with stack values the kernel only reads or fills.
    unsafe {
        let mut lim = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        let limit = if libc::getrlimit(libc::RLIMIT_RTPRIO, &mut lim) == 0 {
            lim.rlim_cur.min(RT_PRIORITY as libc::rlim_t) as i32
        } else {
            0
        };
        // A privileged process may ask whatever its limit says
        for prio in [RT_PRIORITY, limit] {
            if prio < 1 {
                continue;
            }
            let param = libc::sched_param {
                sched_priority: prio,
            };
            if libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_RR, &param) == 0 {
                return Priority::RealTime(prio);
            }
        }
        let floor = if libc::getrlimit(libc::RLIMIT_NICE, &mut lim) == 0 {
            20 - lim.rlim_cur.min(40) as i32
        } else {
            0
        };
        raise_nice(&[-10, floor.max(-10)])
    }
}

/// The first of `nices` (below 0) the OS accepts for the calling thread.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn raise_nice(nices: &[i32]) -> Priority {
    // SAFETY: gettid and setpriority on the calling thread's own id.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        for &nice in nices {
            if nice < 0 && libc::setpriority(libc::PRIO_PROCESS as _, tid, nice) == 0 {
                return Priority::Nice(nice);
            }
        }
    }
    Priority::Unchanged
}

#[cfg(windows)]
fn raise_windows() -> PriorityGuard {
    use windows::Win32::System::Threading::{
        AvSetMmThreadCharacteristicsW, GetCurrentThread, SetThreadPriority,
        THREAD_PRIORITY_TIME_CRITICAL,
    };
    let mut index = 0u32;
    // SAFETY: registers the calling thread with MMCSS; the guard reverts it
    // on this thread.
    if let Ok(h) =
        unsafe { AvSetMmThreadCharacteristicsW(windows::core::w!("Pro Audio"), &mut index) }
    {
        return PriorityGuard {
            got: Priority::ProAudio,
            mmcss: Some(h),
        };
    }
    // SAFETY: the pseudo-handle of the calling thread.
    let got = if unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) }
        .is_ok()
    {
        Priority::TimeCritical
    } else {
        Priority::Unchanged
    };
    PriorityGuard { got, mmcss: None }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ringbuf::traits::{Consumer, Observer, Split};
    use std::sync::Mutex;

    /// The arrival clock reads the arrival time only while an item is
    /// applied, the wall clock otherwise.
    #[test]
    fn the_arrival_clock_reads_the_arrival_while_applying() {
        let clock = ArrivalClock::new();
        let t = Instant::now();
        std::thread::sleep(Duration::from_millis(5));
        let inside = clock.at(t, || clock.now());
        assert_eq!(
            inside.duration_since(t),
            Duration::ZERO,
            "the arrival, to the ns"
        );
        assert!(
            clock.now() >= t + Duration::from_millis(5),
            "the wall clock again"
        );
        // Before the clock existed: its start
        let old = clock.base - Duration::from_millis(1);
        assert_eq!(clock.at(old, || clock.now()), clock.base);
    }

    /// The hand-over keeps order, never blocks, and drops (not waits) when
    /// full.
    #[test]
    fn the_handover_keeps_order_and_never_blocks() {
        let (tx, rx) = handover();
        for i in 0..HANDOVER_CAP as u32 {
            assert!(tx.send(Inbound::Eot { key: 1, next: i }));
        }
        let t = Instant::now();
        assert!(!tx.send(Inbound::Eot { key: 1, next: 0 }), "full: dropped");
        assert!(t.elapsed() < Duration::from_millis(50), "and not waited");
        for i in 0..HANDOVER_CAP as u32 {
            match rx.try_recv().map(|a| a.item) {
                Some(Inbound::Eot { next, .. }) => assert_eq!(next, i),
                other => panic!("{other:?}"),
            }
        }
        assert!(rx.try_recv().is_none());
        drop(rx);
        assert!(!tx.send(Inbound::Eot { key: 1, next: 0 }), "mixer gone");
    }

    /// What the test host saw.
    #[derive(Default)]
    struct Seen {
        frames: u32,
        opened: Vec<u32>,
        failed: u32,
        played: u32,
        mix_threads: Vec<String>,
        mixed_at: Vec<Instant>,
    }

    struct TestHost {
        wanted: Arc<AtomicBool>,
        seen: Arc<Mutex<Seen>>,
    }

    impl MixHost for TestHost {
        fn wanted(&mut self) -> bool {
            self.wanted.load(Ordering::Relaxed)
        }
        fn mix(&mut self, stereo: &mut [f32], _wanted: bool) {
            stereo.fill(0.25);
            let mut s = self.seen.lock().unwrap();
            s.frames += 1;
            s.mixed_at.push(Instant::now());
            let name = std::thread::current().name().unwrap_or("").to_string();
            if !s.mix_threads.contains(&name) {
                s.mix_threads.push(name);
            }
        }
        fn played(&mut self, _stereo: &[f32], _queued: usize) {
            self.seen.lock().unwrap().played += 1;
        }
        fn opened(&mut self, rate: u32) {
            self.seen.lock().unwrap().opened.push(rate);
        }
        fn open_failed(&mut self, _error: &anyhow::Error) {
            self.seen.lock().unwrap().failed += 1;
        }
    }

    /// A fake device: a thread that eats `period` frames every `every`,
    /// notifying the mixer after each, until dropped.
    struct FakeDevice {
        stop: Arc<AtomicBool>,
        join: Option<JoinHandle<()>>,
    }

    impl Drop for FakeDevice {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
        }
    }

    fn fake_device(
        wake: &Arc<MixWake>,
        period: usize,
        every: Duration,
        delay: Duration,
    ) -> anyhow::Result<(FakeDevice, ringbuf::HeapProd<f32>, u32)> {
        std::thread::sleep(delay); // a slow open
        let (producer, mut consumer) = ringbuf::HeapRb::<f32>::new(48_000 / 5 * 2).split();
        let stop = Arc::new(AtomicBool::new(false));
        let join = std::thread::spawn({
            let stop = stop.clone();
            let wake = wake.clone();
            move || {
                let mut buf = vec![0.0f32; period * 2];
                while !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(every);
                    let _ = consumer.pop_slice(&mut buf);
                    wake.notify();
                }
            }
        });
        Ok((
            FakeDevice {
                stop,
                join: Some(join),
            },
            producer,
            48_000,
        ))
    }

    /// The loop runs on its own thread, keeps mixing on its 20 ms clock
    /// while the device is still opening (the open is not on the mix path),
    /// then runs on the device's callbacks, and closes the stream a cushion
    /// after voice ends.
    #[test]
    fn the_mix_thread_runs_off_the_device_open() {
        let wanted = Arc::new(AtomicBool::new(true));
        let seen = Arc::new(Mutex::new(Seen::default()));
        let host = TestHost {
            wanted: wanted.clone(),
            seen: seen.clone(),
        };
        let opens = Arc::new(AtomicU64::new(0));
        let open = {
            let opens = opens.clone();
            move |wake: &Arc<MixWake>| {
                opens.fetch_add(1, Ordering::Relaxed);
                fake_device(
                    wake,
                    480,
                    Duration::from_millis(10),
                    Duration::from_millis(200),
                )
            }
        };
        let mixer = MixThread::spawn(
            "test-mixer",
            host,
            open,
            Arc::new(AtomicBool::new(false)),
            MixOptions {
                raise_priority: false,
                ..Default::default()
            },
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(150));
        {
            let s = seen.lock().unwrap();
            assert!(s.opened.is_empty(), "still opening");
            assert!(
                s.frames >= 3,
                "mixed {} frames during a slow open",
                s.frames
            );
            assert_eq!(s.played, 0, "nothing played without a stream");
        }
        std::thread::sleep(Duration::from_millis(400));
        {
            let s = seen.lock().unwrap();
            assert_eq!(s.opened, vec![48_000]);
            assert!(s.played > 5, "plays once open");
            assert_eq!(s.mix_threads, vec!["test-mixer".to_string()]);
        }
        wanted.store(false, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(400));
        let frames = seen.lock().unwrap().frames;
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            seen.lock().unwrap().frames >= frames + 3,
            "no stream: the 20 ms clock goes on"
        );
        assert_eq!(opens.load(Ordering::Relaxed), 1, "opened once");
        mixer.join();
    }

    /// A failed open is retried, at most once a second.
    #[test]
    fn a_failed_open_is_retried_once_a_second() {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let host = TestHost {
            wanted: Arc::new(AtomicBool::new(true)),
            seen: seen.clone(),
        };
        let open = |_: &Arc<MixWake>| -> anyhow::Result<((), ringbuf::HeapProd<f32>, u32)> {
            anyhow::bail!("no device")
        };
        let mixer = MixThread::spawn(
            "test-mixer-fail",
            host,
            open,
            Arc::new(AtomicBool::new(false)),
            MixOptions {
                raise_priority: false,
                ..Default::default()
            },
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        mixer.join();
        let s = seen.lock().unwrap();
        assert!(
            (2..=3).contains(&s.failed),
            "at once, then a second later: {}",
            s.failed
        );
        assert!(s.frames >= 50, "and the clock went on: {}", s.frames);
    }

    /// The device's wake reaches the parked thread, and says how late.
    #[test]
    fn a_notify_wakes_the_thread_and_stamps_it() {
        let wake = MixWake::new();
        let (tx, rx) = mpsc::channel();
        let j = std::thread::spawn({
            let wake = wake.clone();
            move || {
                let _ = wake.thread.set(std::thread::current());
                tx.send(()).unwrap();
                let t = Instant::now();
                while wake.stamp.load(Ordering::Relaxed) == 0 {
                    std::thread::park_timeout(Duration::from_secs(5));
                }
                (t.elapsed(), wake.take_since_notify())
            }
        });
        rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(20));
        wake.notify();
        let (waited, late) = j.join().unwrap();
        assert!(waited < Duration::from_secs(4), "woken, not timed out");
        assert!(late.is_some_and(|l| l < Duration::from_secs(1)));
        assert!(wake.take_since_notify().is_none(), "read once");
    }

    /// The loop tops the ring up to the cushion and no further: on a 10 ms
    /// device, once its first steady callback has spoken, the ring never
    /// holds more than the three-frame floor and the frame that crossed it.
    #[test]
    fn the_loop_keeps_the_ring_at_the_cushion() {
        let _guard = crate::PLAYBACK_STATS_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let fill = Arc::new(AtomicU64::new(0));
        let seen = Arc::new(Mutex::new(Seen::default()));
        let host = TestHost {
            wanted: Arc::new(AtomicBool::new(true)),
            seen: seen.clone(),
        };
        let open = {
            let fill = fill.clone();
            move |wake: &Arc<MixWake>| {
                crate::reset_playback_stats();
                let (producer, mut consumer) = ringbuf::HeapRb::<f32>::new(48_000 / 5 * 2).split();
                let stop = Arc::new(AtomicBool::new(false));
                let join = std::thread::spawn({
                    let (stop, wake, fill) = (stop.clone(), wake.clone(), fill.clone());
                    move || {
                        let mut buf = vec![0.0f32; 480 * 2];
                        let mut most = 0;
                        let start = Instant::now();
                        while !stop.load(Ordering::Relaxed) {
                            std::thread::sleep(Duration::from_millis(10));
                            if start.elapsed() > Duration::from_millis(300) {
                                most = most.max(consumer.occupied_len());
                                fill.store(most as u64, Ordering::Relaxed);
                            }
                            crate::note_request(480 * 2);
                            let _ = consumer.pop_slice(&mut buf);
                            wake.notify();
                        }
                    }
                });
                Ok((
                    FakeDevice {
                        stop,
                        join: Some(join),
                    },
                    producer,
                    48_000,
                ))
            }
        };
        let mixer = MixThread::spawn(
            "test-mixer-ring",
            host,
            open,
            Arc::new(AtomicBool::new(false)),
            MixOptions {
                raise_priority: false,
                ..Default::default()
            },
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(700));
        mixer.join();
        crate::reset_playback_stats();
        let most = fill.load(Ordering::Relaxed) as usize;
        assert!(most > 0, "the device was fed");
        assert!(
            most < (MIN_FILL_FRAMES + 1) * FRAME_STEREO,
            "the ring held {most} samples"
        );
        assert!(seen.lock().unwrap().played > 20);
    }

    /// A fake device whose first stream dies after `dies_after`: its error
    /// raises `restart` and it never calls back again (a Bluetooth profile
    /// switch, an endpoint invalidated right after the open). Later opens
    /// get a live 10 ms device. `alive` is lowered to kill the first stream
    /// early instead.
    fn dying_device(
        restart: Arc<AtomicBool>,
        dies_after: Duration,
        alive: Arc<AtomicBool>,
        opens: Arc<AtomicU64>,
    ) -> impl FnMut(&Arc<MixWake>) -> anyhow::Result<(FakeDevice, ringbuf::HeapProd<f32>, u32)>
    {
        move |wake: &Arc<MixWake>| {
            let n = opens.fetch_add(1, Ordering::Relaxed) + 1;
            if n > 1 {
                return fake_device(wake, 480, Duration::from_millis(10), Duration::ZERO);
            }
            let (producer, mut consumer) = ringbuf::HeapRb::<f32>::new(48_000 / 5 * 2).split();
            let stop = Arc::new(AtomicBool::new(false));
            let join = std::thread::spawn({
                let (stop, wake, restart, alive) =
                    (stop.clone(), wake.clone(), restart.clone(), alive.clone());
                move || {
                    let start = Instant::now();
                    let mut buf = vec![0.0f32; 480 * 2];
                    while !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(10));
                        if start.elapsed() > dies_after || !alive.load(Ordering::Relaxed) {
                            restart.store(true, Ordering::Relaxed);
                            while !stop.load(Ordering::Relaxed) {
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            return;
                        }
                        let _ = consumer.pop_slice(&mut buf);
                        wake.notify();
                    }
                }
            });
            Ok((
                FakeDevice {
                    stop,
                    join: Some(join),
                },
                producer,
                48_000,
            ))
        }
    }

    /// The longest time between two mixed frames after `from`.
    fn longest_gap(seen: &Seen, from: Instant) -> Duration {
        seen.mixed_at
            .windows(2)
            .filter(|w| w[0] >= from)
            .map(|w| w[1] - w[0])
            .max()
            .unwrap_or_default()
    }

    /// A stream that dies within a second of its open (the reopen is still
    /// throttled) does not stop the mix: the loop goes back to its 20 ms
    /// clock within a few frames, catches up the frames since the device
    /// was last heard, and the lanes drain as before (review F2: 724 ms
    /// without a frame). Then the device is opened again.
    #[test]
    fn a_stream_that_dies_right_after_its_open_keeps_the_clock() {
        let _guard = crate::PLAYBACK_STATS_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        crate::reset_playback_stats();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let host = TestHost {
            wanted: Arc::new(AtomicBool::new(true)),
            seen: seen.clone(),
        };
        let restart = Arc::new(AtomicBool::new(false));
        let opens = Arc::new(AtomicU64::new(0));
        let start = Instant::now();
        let mixer = MixThread::spawn(
            "test-mixer-dies",
            host,
            dying_device(
                restart.clone(),
                Duration::from_millis(300),
                Arc::new(AtomicBool::new(true)),
                opens.clone(),
            ),
            restart,
            MixOptions {
                raise_priority: false,
                ..Default::default()
            },
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(1600));
        mixer.join();
        crate::reset_playback_stats();
        let s = seen.lock().unwrap();
        let gap = longest_gap(&s, start + Duration::from_millis(50));
        assert!(gap < Duration::from_millis(120), "no frame for {gap:?}");
        // From the death to the reopen the clock owes one frame per 20 ms
        let dead: Vec<_> = s
            .mixed_at
            .iter()
            .filter(|&&t| {
                t >= start + Duration::from_millis(450) && t < start + Duration::from_millis(950)
            })
            .collect();
        assert!(
            (20..=30).contains(&dead.len()),
            "{} frames in 500 ms of a dead device",
            dead.len()
        );
        assert_eq!(opens.load(Ordering::Relaxed), 2, "and opened again");
        assert_eq!(s.opened.len(), 2);
    }

    /// A stream that dies while its close is counted down (the connection
    /// stopped being heard a moment before): the loop counts the rest on
    /// the clock and closes it, instead of parking on the dead device for
    /// good (its wait still thinks nobody listens, so neither a rejoin nor
    /// the end of the throttle would reach it), and a rejoin opens the
    /// device again.
    #[test]
    fn a_stream_that_dies_while_nobody_listens_does_not_stall_the_loop() {
        let _guard = crate::PLAYBACK_STATS_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        crate::reset_playback_stats();
        let wanted = Arc::new(AtomicBool::new(true));
        let seen = Arc::new(Mutex::new(Seen::default()));
        let host = TestHost {
            wanted: wanted.clone(),
            seen: seen.clone(),
        };
        let restart = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));
        let opens = Arc::new(AtomicU64::new(0));
        let mixer = MixThread::spawn(
            "test-mixer-leave",
            host,
            dying_device(
                restart.clone(),
                Duration::from_secs(3600),
                alive.clone(),
                opens.clone(),
            ),
            restart,
            MixOptions {
                raise_priority: false,
                ..Default::default()
            },
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        wanted.store(false, Ordering::Relaxed);
        // The loop sees it at the next callback, then the device dies
        std::thread::sleep(Duration::from_millis(50));
        alive.store(false, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(1200));
        let frames = seen.lock().unwrap().frames;
        wanted.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(400));
        mixer.join();
        crate::reset_playback_stats();
        let s = seen.lock().unwrap();
        assert!(s.frames >= frames + 10, "the loop runs after the rejoin");
        assert_eq!(opens.load(Ordering::Relaxed), 2, "the device opened again");
        assert_eq!(s.opened.len(), 2);
    }

    /// A device switch asked for within a second of the last open waits out
    /// the throttle on the live stream, which keeps pacing the loop: the
    /// ring is never fed past its cushion (1.14 mixed once per callback
    /// there, filling it).
    #[test]
    fn a_live_stream_with_a_reopen_pending_is_not_overfed() {
        let _guard = crate::PLAYBACK_STATS_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let fill = Arc::new(AtomicU64::new(0));
        let seen = Arc::new(Mutex::new(Seen::default()));
        let host = TestHost {
            wanted: Arc::new(AtomicBool::new(true)),
            seen: seen.clone(),
        };
        let restart = Arc::new(AtomicBool::new(false));
        let open = {
            let (fill, restart) = (fill.clone(), restart.clone());
            move |wake: &Arc<MixWake>| {
                crate::reset_playback_stats();
                let (producer, mut consumer) = ringbuf::HeapRb::<f32>::new(48_000 / 5 * 2).split();
                let stop = Arc::new(AtomicBool::new(false));
                let join = std::thread::spawn({
                    let (stop, wake, fill, restart) =
                        (stop.clone(), wake.clone(), fill.clone(), restart.clone());
                    move || {
                        let mut buf = vec![0.0f32; 480 * 2];
                        let mut most = 0;
                        let start = Instant::now();
                        while !stop.load(Ordering::Relaxed) {
                            std::thread::sleep(Duration::from_millis(10));
                            let t = start.elapsed();
                            if t > Duration::from_millis(250) {
                                // The user picked another output device
                                restart.store(true, Ordering::Relaxed);
                            }
                            if t > Duration::from_millis(350) && t < Duration::from_millis(900) {
                                most = most.max(consumer.occupied_len());
                                fill.store(most as u64, Ordering::Relaxed);
                            }
                            crate::note_request(480 * 2);
                            let _ = consumer.pop_slice(&mut buf);
                            wake.notify();
                        }
                    }
                });
                Ok((
                    FakeDevice {
                        stop,
                        join: Some(join),
                    },
                    producer,
                    48_000,
                ))
            }
        };
        let mixer = MixThread::spawn(
            "test-mixer-switch",
            host,
            open,
            restart,
            MixOptions {
                raise_priority: false,
                ..Default::default()
            },
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(900));
        mixer.join();
        crate::reset_playback_stats();
        let most = fill.load(Ordering::Relaxed) as usize;
        assert!(most > 0, "the device was fed");
        assert!(
            most < (MIN_FILL_FRAMES + 2) * FRAME_STEREO,
            "the ring held {most} samples"
        );
        assert_eq!(seen.lock().unwrap().opened.len(), 1, "still throttled");
    }
}
