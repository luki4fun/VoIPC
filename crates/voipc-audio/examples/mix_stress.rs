//! mix_stress — the playback crack class on REAL scheduling (1.15, T1.3).
//!
//! The voice bench runs in virtual time: its mixer mixes at the instant the
//! device asks, at no CPU cost. This harness runs the mix loop on this
//! machine's real scheduler, against a simulated playback device driven by a
//! real timer, with a receive path pushing real Opus packets for several
//! talkers, while busy threads load the CPUs. It counts what the listener
//! would hear (underruns: callbacks the ring could not fill) and why (how late
//! the mixer woke after the device called).
//!
//! The mixers compared:
//! - `task`: the mix loop as 1.14 ran it (network.rs `voice_mixer_task` at
//!   9315dc0): a task on a shared multi-thread tokio runtime, woken by the
//!   device through `tokio::sync::Notify`, holding the lanes' mutex across
//!   every decode while the receive task pushes under that same mutex.
//! - `thread`: the 1.15 product driver, `voipc_audio::mix_thread::MixThread`
//!   with its raised priority, fed through `handover()`.
//! - `thread-plain`: the same, without the raised priority (what a user gets
//!   when the OS refuses it).
//!
//! All three use the product's `Playout` (cushion, limiter), `wake`, `Lane`
//! (jitter buffer, decoder) and `playback::fill_output` (the device side,
//! with its underrun count). The device thread runs SCHED_FIFO 40 when it may
//! (a real device's callback thread is real-time: PipeWire, AAudio), on an
//! absolute-deadline timer, so its own lateness does not drift; it is
//! reported as a control.
//!
//!   cargo run --release --example mix_stress -p voipc-audio -- [options]
//!     --cpus K        pin the whole process to CPUs 0..K (default 4: a laptop)
//!     --seconds S     per row (default 20)
//!     --talkers N     (default 8)
//!     --period F      device callback in frames at 48 kHz (default 480: 10 ms)
//!     --loads L,..    busy threads per row (default 0,K,2K,4K)
//!     --floors F,..   cushion floors in frames (default 3,2)
//!     --modes M,..    task,thread,thread-plain (default all)
//!     --block MS      also block every runtime worker MS ms out of every
//!                     200 ms (blocking work on async workers: a sync lock,
//!                     a file write, 1.14's own device open and close)
//!
//! Linux only (CPU affinity, SCHED_FIFO). A measurement, not a test.

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("mix_stress runs on Linux only");
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use voipc_audio::mix_thread::{
        handover, ArrivalClock, HandoverRx, HandoverTx, Inbound, MixHost, MixOptions, MixThread,
        MixWake,
    };
    use voipc_audio::playback::fill_output;
    use voipc_audio::voice_mix::{wake, Lane, LaneFrame, Playout, Wake};

    const FRAME: usize = 960;

    struct Args {
        cpus: usize,
        seconds: u64,
        talkers: usize,
        period: usize,
        loads: Vec<usize>,
        floors: Vec<usize>,
        modes: Vec<String>,
        block: u64,
    }

    fn args() -> Args {
        let mut a = Args {
            cpus: 4,
            seconds: 20,
            talkers: 8,
            period: 480,
            loads: Vec::new(),
            floors: vec![3, 2],
            modes: vec!["task".into(), "thread".into(), "thread-plain".into()],
            block: 0,
        };
        let list =
            |v: String| -> Vec<usize> { v.split(',').filter_map(|x| x.parse().ok()).collect() };
        let mut it = std::env::args().skip(1);
        while let Some(k) = it.next() {
            match k.as_str() {
                "--cpus" => a.cpus = it.next().and_then(|v| v.parse().ok()).unwrap_or(4),
                "--seconds" => a.seconds = it.next().and_then(|v| v.parse().ok()).unwrap_or(20),
                "--talkers" => a.talkers = it.next().and_then(|v| v.parse().ok()).unwrap_or(8),
                "--period" => a.period = it.next().and_then(|v| v.parse().ok()).unwrap_or(480),
                "--loads" => a.loads = list(it.next().unwrap_or_default()),
                "--floors" => a.floors = list(it.next().unwrap_or_default()),
                "--modes" => {
                    a.modes = it
                        .next()
                        .unwrap_or_default()
                        .split(',')
                        .map(String::from)
                        .collect()
                }
                "--block" => a.block = it.next().and_then(|v| v.parse().ok()).unwrap_or(30),
                other => panic!("unknown option {other}"),
            }
        }
        if a.loads.is_empty() {
            a.loads = vec![0, a.cpus, 2 * a.cpus, 4 * a.cpus];
        }
        a
    }

    pub fn main() {
        let a = args();
        // SAFETY: the calling thread's own affinity mask, before any thread
        // exists; every thread made later inherits it.
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            for c in 0..a.cpus {
                libc::CPU_SET(c, &mut set);
            }
            assert_eq!(
                libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set),
                0,
                "sched_setaffinity"
            );
        }
        let packets = encode_talkers(a.talkers);
        println!(
            "mix_stress: {} CPUs, {} talkers, device {} frames ({:.2} ms), {} s per row{}",
            a.cpus,
            a.talkers,
            a.period,
            a.period as f64 / 48.0,
            a.seconds,
            if a.block > 0 {
                format!(", runtime workers blocked {} ms / 200 ms", a.block)
            } else {
                String::new()
            }
        );
        println!(
            "| mode | busy threads | floor | underruns | short reads | wake p50 / p99 / p99.9 / max ms | wakes > 5 / > 20 ms | longest frame gap ms | hand-over p99 / max ms | stalls > 1 ms | mix p99 ms | device late p99 / max ms |"
        );
        println!("|---|---|---|---|---|---|---|---|---|---|---|---|");
        for &load in &a.loads {
            for &floor in &a.floors {
                for mode in &a.modes {
                    let r = run_row(&a, mode, load, floor, &packets);
                    println!(
                        "| {mode} | {load} | {floor} | {} | {} | {:.3} / {:.3} / {:.3} / {:.3} | {} / {} | {:.1} | {:.3} / {:.3} | {} | {:.3} | {:.3} / {:.3} |",
                        r.underruns,
                        r.short,
                        r.wake.0,
                        r.wake.1,
                        r.wake.2,
                        r.wake.3,
                        r.late5,
                        r.late20,
                        r.gap,
                        r.handover.1,
                        r.handover.3,
                        r.stalls,
                        r.mix.1,
                        r.device.1,
                        r.device.3,
                    );
                }
            }
        }
    }

    /// One second of packets per talker (a tone and noise; the app's encoder:
    /// CBR 48 kbps, FEC), played in a loop.
    fn encode_talkers(n: usize) -> Vec<Vec<Vec<u8>>> {
        (0..n)
            .map(|t| {
                let mut enc = voipc_audio::encoder::Encoder::new().expect("encoder");
                let mut x = 0x9e37_79b9u32.wrapping_mul(t as u32 + 1);
                (0..50)
                    .map(|f| {
                        let pcm: Vec<f32> = (0..FRAME)
                            .map(|k| {
                                x ^= x << 13;
                                x ^= x >> 17;
                                x ^= x << 5;
                                let i = (f * FRAME + k) as f32;
                                0.2 * (i * (0.02 + 0.003 * t as f32)).sin()
                                    + 0.02 * (x as f32 / u32::MAX as f32 - 0.5)
                            })
                            .collect();
                        enc.encode(&pcm).expect("encode")
                    })
                    .collect()
            })
            .collect()
    }

    /// Percentiles (p50, p99, p99.9, max) of `v` in ms.
    fn pct(v: &mut [f64]) -> (f64, f64, f64, f64) {
        if v.is_empty() {
            return (0.0, 0.0, 0.0, 0.0);
        }
        v.sort_by(|a, b| a.total_cmp(b));
        let q = |p: f64| v[((v.len() - 1) as f64 * p) as usize];
        (q(0.5), q(0.99), q(0.999), *v.last().unwrap())
    }

    #[derive(Default)]
    struct Samples {
        /// The longest time between two mixed frames after the warm-up.
        gap: f64,
        wake: Vec<f64>,
        handover: Vec<f64>,
        mix: Vec<f64>,
        device: Vec<f64>,
        short: u64,
        underruns: u64,
    }

    struct Row {
        gap: f64,
        underruns: u64,
        short: u64,
        wake: (f64, f64, f64, f64),
        late5: usize,
        late20: usize,
        handover: (f64, f64, f64, f64),
        stalls: usize,
        mix: (f64, f64, f64, f64),
        device: (f64, f64, f64, f64),
    }

    fn ms(d: Duration) -> f64 {
        d.as_secs_f64() * 1000.0
    }

    /// Busy threads at normal priority until `stop`.
    fn hogs(n: usize, stop: &Arc<AtomicBool>) -> Vec<std::thread::JoinHandle<()>> {
        (0..n)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    let mut x = 1u64;
                    while !stop.load(Ordering::Relaxed) {
                        for _ in 0..10_000 {
                            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                        }
                        std::hint::black_box(x);
                    }
                })
            })
            .collect()
    }

    /// How the simulated device wakes its mixer.
    #[derive(Clone)]
    enum Waker {
        Notify(Arc<tokio::sync::Notify>),
        Thread(Arc<MixWake>),
    }

    /// The device: every `period` frames on an absolute timer, at SCHED_FIFO
    /// 40 when allowed, a `fill_output` callback, then the wake; it stamps
    /// the callback for the task mixer's late-wake reading.
    fn device(
        period: usize,
        mut consumer: ringbuf::HeapCons<f32>,
        waker: Waker,
        stamp: Arc<AtomicU64>,
        t0: Instant,
        stop: Arc<AtomicBool>,
        samples: Arc<Mutex<Samples>>,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            // SAFETY: the calling thread's own scheduling, a stack value.
            unsafe {
                let p = libc::sched_param { sched_priority: 40 };
                let _ = libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &p);
            }
            let step = Duration::from_nanos(period as u64 * 1_000_000_000 / 48_000);
            let start = Instant::now();
            let warm = start + Duration::from_secs(1);
            let mut data = vec![0.0f32; period * 2];
            let mut scratch = Vec::new();
            let mut k = 0u32;
            let (mut late, mut short) = (Vec::new(), 0u64);
            while !stop.load(Ordering::Relaxed) {
                k += 1;
                let due = start + step * k;
                let now = Instant::now();
                if due > now {
                    std::thread::sleep(due - now);
                }
                let at = Instant::now();
                let read = fill_output(&mut consumer, &mut data, 2, &mut scratch, true, k == 1);
                if at > warm {
                    late.push(ms(at.saturating_duration_since(due)));
                    if read < period {
                        short += 1;
                    }
                }
                // The first callback the mixer has not seen (as MixWake)
                let _ = stamp.compare_exchange(
                    0,
                    t0.elapsed().as_nanos() as u64 + 1,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                );
                match &waker {
                    Waker::Notify(n) => n.notify_one(),
                    Waker::Thread(w) => w.notify(),
                }
            }
            let mut s = samples.lock().unwrap();
            s.device = late;
            s.short = short;
        })
    }

    /// The receive path: a task on the runtime sending one packet per talker
    /// every 20 ms, timing each hand-over (the 1.14 lock + push, or the 1.15
    /// queue).
    fn receive(
        rt: &tokio::runtime::Runtime,
        packets: Vec<Vec<Vec<u8>>>,
        to: Feed,
        stop: Arc<AtomicBool>,
        samples: Arc<Mutex<Samples>>,
    ) -> tokio::task::JoinHandle<()> {
        rt.spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(20));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
            let mut seq = 0u32;
            let mut times = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                tick.tick().await;
                for (t, frames) in packets.iter().enumerate() {
                    let opus = frames[seq as usize % frames.len()].clone();
                    let key = t as u32 + 1;
                    let begin = Instant::now();
                    match &to {
                        Feed::Locked(map, clock) => {
                            let mut map = map.lock().unwrap();
                            map.entry(key)
                                .or_insert_with(|| Lane::with_clock(clock.clone()).expect("lane"))
                                .push_voice(seq, opus);
                        }
                        Feed::Queue(tx) => {
                            tx.send(Inbound::Voice {
                                key,
                                sequence: seq,
                                opus,
                            });
                        }
                    }
                    times.push(ms(begin.elapsed()));
                }
                seq += 1;
            }
            samples.lock().unwrap().handover = times;
        })
    }

    enum Feed {
        Locked(Arc<Mutex<HashMap<u32, Lane<ArrivalClock>>>>, ArrivalClock),
        Queue(HandoverTx),
    }

    /// One frame of every lane, summed (the decode is what costs).
    fn mix_lanes<'a>(lanes: impl Iterator<Item = &'a mut Lane<ArrivalClock>>, stereo: &mut [f32]) {
        for lane in lanes {
            if let LaneFrame::Pcm(pcm) = lane.next_frame(&mut ()) {
                for (pair, s) in stereo.as_chunks_mut::<2>().0.iter_mut().zip(pcm) {
                    pair[0] += 0.1 * s;
                    pair[1] += 0.1 * s;
                }
            }
        }
    }

    /// The 1.15 product driver's host: lanes fed through the hand-over.
    struct Host {
        inbox: HandoverRx,
        clock: ArrivalClock,
        lanes: HashMap<u32, Lane<ArrivalClock>>,
        samples: Arc<Mutex<Samples>>,
        mix_times: Vec<f64>,
        wakes: Vec<f64>,
        warm: Instant,
        last_mix: Option<Instant>,
        gap: f64,
    }

    impl MixHost for Host {
        fn wanted(&mut self) -> bool {
            true
        }
        fn mix(&mut self, stereo: &mut [f32], _wanted: bool) {
            let begin = Instant::now();
            if let Some(last) = self.last_mix.replace(begin) {
                if begin > self.warm {
                    self.gap = self.gap.max(ms(begin - last));
                }
            }
            while let Some(a) = self.inbox.try_recv() {
                if let Inbound::Voice {
                    key,
                    sequence,
                    opus,
                } = a.item
                {
                    let clock = self.clock.clone();
                    let lane = self
                        .lanes
                        .entry(key)
                        .or_insert_with(|| Lane::with_clock(clock).expect("lane"));
                    self.clock.at(a.at, || lane.push_voice(sequence, opus));
                }
            }
            mix_lanes(self.lanes.values_mut(), stereo);
            if begin > self.warm {
                self.mix_times.push(ms(begin.elapsed()));
            }
        }
        fn woke(&mut self, late: Duration) {
            if Instant::now() > self.warm {
                self.wakes.push(ms(late));
            }
        }
        fn underruns(&mut self, gaps: u32) {
            self.samples.lock().unwrap().underruns += gaps as u64;
        }
    }

    impl Drop for Host {
        fn drop(&mut self) {
            let mut s = self.samples.lock().unwrap();
            s.mix = std::mem::take(&mut self.mix_times);
            s.wake = std::mem::take(&mut self.wakes);
            s.gap = self.gap;
        }
    }

    fn run_row(a: &Args, mode: &str, load: usize, floor: usize, packets: &[Vec<Vec<u8>>]) -> Row {
        voipc_audio::reset_playback_stats();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let stop = Arc::new(AtomicBool::new(false));
        let samples = Arc::new(Mutex::new(Samples::default()));
        let busy = hogs(load, &stop);
        if a.block > 0 {
            let block = a.block.min(199);
            for _ in 0..rt.metrics().num_workers() {
                let stop = stop.clone();
                rt.spawn(async move {
                    while !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(block)); // blocking on a worker
                        tokio::time::sleep(Duration::from_millis(200 - block)).await;
                    }
                });
            }
        }
        let t0 = Instant::now();
        let warm = t0 + Duration::from_secs(1);
        let stamp = Arc::new(AtomicU64::new(0));
        let mut device_join = None;
        let receive_join;
        let mut thread = None;
        let mut task = None;
        let device_stop = Arc::new(AtomicBool::new(false));
        match mode {
            "task" => {
                let notify = Arc::new(tokio::sync::Notify::new());
                let (producer, consumer) = voipc_audio::playback::playback_ring(48_000);
                let clock = ArrivalClock::new();
                let map = Arc::new(Mutex::new(HashMap::new()));
                receive_join = receive(
                    &rt,
                    packets.to_vec(),
                    Feed::Locked(map.clone(), clock),
                    stop.clone(),
                    samples.clone(),
                );
                device_join = Some(device(
                    a.period,
                    consumer,
                    Waker::Notify(notify.clone()),
                    stamp.clone(),
                    t0,
                    device_stop.clone(),
                    samples.clone(),
                ));
                task = Some(rt.spawn(task_mixer(
                    producer,
                    notify,
                    map,
                    floor,
                    stamp.clone(),
                    t0,
                    warm,
                    stop.clone(),
                    samples.clone(),
                )));
            }
            _ => {
                let (tx, rx) = handover();
                receive_join = receive(
                    &rt,
                    packets.to_vec(),
                    Feed::Queue(tx),
                    stop.clone(),
                    samples.clone(),
                );
                let host = Host {
                    inbox: rx,
                    clock: ArrivalClock::new(),
                    lanes: HashMap::new(),
                    samples: samples.clone(),
                    mix_times: Vec::new(),
                    wakes: Vec::new(),
                    warm,
                    last_mix: None,
                    gap: 0.0,
                };
                let open = {
                    let (stamp, device_stop, samples) =
                        (stamp.clone(), device_stop.clone(), samples.clone());
                    let period = a.period;
                    move |w: &Arc<MixWake>| {
                        voipc_audio::reset_playback_stats();
                        let (producer, consumer) = voipc_audio::playback::playback_ring(48_000);
                        let j = device(
                            period,
                            consumer,
                            Waker::Thread(w.clone()),
                            stamp.clone(),
                            t0,
                            device_stop.clone(),
                            samples.clone(),
                        );
                        Ok((DeviceJoin(Some(j), device_stop.clone()), producer, 48_000))
                    }
                };
                thread = Some(
                    MixThread::spawn(
                        "mix-stress",
                        host,
                        open,
                        Arc::new(AtomicBool::new(false)),
                        MixOptions {
                            raise_priority: mode == "thread",
                            min_fill: floor,
                        },
                    )
                    .expect("mix thread"),
                );
            }
        }
        std::thread::sleep(Duration::from_secs(a.seconds));
        // The device first, so a mixer that stops is not counted as a hole
        device_stop.store(true, Ordering::Relaxed);
        if let Some(j) = device_join {
            let _ = j.join();
        }
        std::thread::sleep(Duration::from_millis(50));
        stop.store(true, Ordering::Relaxed);
        if let Some(t) = thread {
            t.join(); // its device thread drops the (stopped) device
        }
        if let Some(t) = task {
            let _ = rt.block_on(t);
        }
        let _ = rt.block_on(receive_join);
        for h in busy {
            let _ = h.join();
        }
        rt.shutdown_timeout(Duration::from_secs(1));
        let mut s = samples.lock().unwrap();
        s.underruns += voipc_audio::take_underruns() as u64;
        let wake = pct(&mut s.wake);
        let late5 = s.wake.iter().filter(|&&w| w > 5.0).count();
        let late20 = s.wake.iter().filter(|&&w| w > 20.0).count();
        let stalls = s.handover.iter().filter(|&&w| w > 1.0).count();
        Row {
            gap: s.gap,
            underruns: s.underruns,
            short: s.short,
            wake,
            late5,
            late20,
            handover: pct(&mut s.handover),
            stalls,
            mix: pct(&mut s.mix),
            device: pct(&mut s.device),
        }
    }

    /// What the thread driver's device thread holds: dropping it stops the
    /// simulated device.
    struct DeviceJoin(Option<std::thread::JoinHandle<()>>, Arc<AtomicBool>);

    impl Drop for DeviceJoin {
        fn drop(&mut self) {
            self.1.store(true, Ordering::Relaxed);
            if let Some(j) = self.0.take() {
                let _ = j.join();
            }
        }
    }

    /// The 1.14 mix loop (network.rs `voice_mixer_task` at 9315dc0), on the
    /// product's `Playout` and `wake`: a task woken by `Notify`, the lanes'
    /// mutex held across every decode.
    #[allow(clippy::too_many_arguments)]
    async fn task_mixer(
        mut producer: ringbuf::HeapProd<f32>,
        notify: Arc<tokio::sync::Notify>,
        lanes: Arc<Mutex<HashMap<u32, Lane<ArrivalClock>>>>,
        floor: usize,
        stamp: Arc<AtomicU64>,
        t0: Instant,
        warm: Instant,
        stop: Arc<AtomicBool>,
        samples: Arc<Mutex<Samples>>,
    ) {
        let mut playout = Playout::new();
        playout.stream_opened(48_000);
        playout.set_min_fill(floor);
        let mut stereo = vec![0.0f32; FRAME * 2];
        let (mut wakes, mut mixes, mut gaps) = (Vec::new(), Vec::new(), 0u64);
        let (mut last_mix, mut longest): (Option<Instant>, f64) = (None, 0.0);
        while !stop.load(Ordering::Relaxed) {
            if playout.stats_due() {
                gaps += playout.roll_stats() as u64;
            }
            let cushion = playout.cushion();
            loop {
                match wake(Some(&producer), cushion) {
                    Wake::Tick(t) => {
                        tokio::time::sleep(t).await;
                        break;
                    }
                    Wake::Mix => break,
                    Wake::Device(t) => {
                        let _ = tokio::time::timeout(t, notify.notified()).await;
                        let ns = stamp.swap(0, Ordering::Relaxed);
                        if ns != 0 && Instant::now() > warm {
                            let late = t0.elapsed().saturating_sub(Duration::from_nanos(ns - 1));
                            wakes.push(ms(late));
                        }
                    }
                }
                if stop.load(Ordering::Relaxed) {
                    break;
                }
            }
            if stop.load(Ordering::Relaxed) {
                break; // no last frame after the device stopped
            }
            let begin = Instant::now();
            if let Some(last) = last_mix.replace(begin) {
                if begin > warm {
                    longest = longest.max(ms(begin - last));
                }
            }
            stereo.fill(0.0);
            {
                let mut map = lanes.lock().unwrap();
                mix_lanes(map.values_mut(), &mut stereo);
            }
            if begin > warm {
                mixes.push(ms(begin.elapsed()));
            }
            let _ = playout.finish_frame(&mut stereo, Some(&mut producer), |_, _| {});
        }
        let mut s = samples.lock().unwrap();
        s.wake = wakes;
        s.mix = mixes;
        s.gap = longest;
        s.underruns += gaps;
    }
}
