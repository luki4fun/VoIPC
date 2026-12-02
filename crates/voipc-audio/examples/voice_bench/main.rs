//! voice_bench — the offline voice yardstick. Drives the PRODUCT code the
//! app runs (voipc-audio's `voice_send::CaptureChain` and `FrameAssembler`,
//! `capture::push_input`, `voice_mix::Lane`, `Playout` and `wake`,
//! `playback::fill_output` and `playback_ring`, the jitter buffer on an
//! injected clock) through the app's loop order, a seeded network and a
//! simulated playback device, all in virtual time: no sleeping, no devices,
//! bit-for-bit repeatable per seed.
//!
//! sender.rs and receiver.rs say what of the app's drivers they still model
//! (the send gate, the loop order, one FLAT lane). Crypto is skipped between
//! the two simulated ends (AES-GCM is bit-exact, so it cannot change audio).
//! tools/voice-bench/README.md: setup, the matrix, how to compare.
//!
//! Usage (see tools/voice-bench/run.sh for the matrix):
//!   voice_bench --out DIR [--input clean|noisy|synthetic] [--echo]
//!     [--speaker p232|p257] [--seconds 60] [--seed 1]
//!     [--net clean|wifi|loss3|ge5|loss10r|tcpstall] [--send-ppm 0]
//!     [--recv-ppm 0] [--device d480|d1024|d2048|d3072|d441]
//!     [--cap-period 480] [--mode vad|always|ptt-held|ptt-cold|ptt-warm]
//!     [--ptt LEAD_MS,LAG_MS[,OPEN_MS[,FIRST_OPEN_MS]]] [--ns on|off]
//!     [--gain 1.0] [--mic-db 0] [--echo-delay-ms R] [--echo-gain-db R] [--rt60 0.3]
//!     [--echo-dev-ppm 0] [--assets DIR]
//!     [--inject gap:N,click:N,clip:N,onset:MS]   (negative controls)
//!     [--diag no-dtx,no-aec,no-fec]   (what-ifs, NOT the product: see sender.rs)
//!     [--mixer-stall START_S:LEN_MS,...]   (B3 control: the mixer misses
//!     its wakes for LEN_MS from START_S; the device drains the ring)
//!     [--protect off|dred|dred:BITRATE:LOSS_PERC:DURATION_10MS|auto]
//!     (the sender's protection step, 1.15.0 T3.3: `dred` the app's burst
//!     protection from the first frame, `auto` the app's policy fed once a
//!     second, 60 ms late, by a modelled relay summary of the link's loss)
//!   --net also takes `sched`: 15 s clean, 20 s of 10 % loss in bursts of 4
//!     on average, 10 s of 3 % independent loss, 15 s clean (FA-3's schedule),
//!     `wifige5`: wifi's delays and blockages with ge5's bursts on top, and
//!     `wificalm`: wifige5 for 20 s, then wifi alone
//!   voice_bench --opus-version   (prints the linked libopus's version string)
//!
//! Writes out.wav (device output, mono, float32, 48 kHz), ref.wav (the
//! clean near-end talker as captured, not shifted), counters.json,
//! timeline.json (phrases, event marks), manifest.json (the linked libopus's
//! version string, the arguments), and for echo scenes mic.wav,
//! echo.wav, aec.wav, sent.wav.

mod netsim;
mod receiver;
mod sender;
mod tracks;
mod util;

use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use serde_json::json;
use voipc_audio::clock::Clock;
use voipc_audio::echo::EchoReference;

use netsim::{Net, Profile};
use receiver::{Device, Receiver};
use sender::{Mode, Packet, Sender};
use tracks::{Track, FS};
use util::{write_wav, Rng, VClock};

const NS_PER_S: f64 = 1e9;
/// The bench's talker id (any non-screen-audio session id).
const SESSION: u32 = 7;

#[derive(Clone)]
struct Args {
    out: PathBuf,
    input: String,
    echo: bool,
    speaker: String,
    seconds: f64,
    seed: u64,
    net: Profile,
    send_ppm: f64,
    recv_ppm: f64,
    device: Device,
    cap_period: usize,
    mode: Mode,
    ns: bool,
    gain: f32,
    /// The microphone's level against the track's (`--mic-db -13`: a quiet
    /// microphone, FA-2 F11). Everything the mic picks up (talker, noise,
    /// echo) is scaled before the capture callback; `--gain` is the app's
    /// input-gain setting on top.
    mic_db: f64,
    echo_delay_ms: Option<f64>,
    echo_gain_db: Option<f64>,
    rt60: f64,
    echo_dev_ppm: f64,
    assets: PathBuf,
    inject: Vec<(String, f64)>,
    diag: sender::Diag,
    /// B3 control: mixer stalls (start s, length ms), see receiver.rs.
    mixer_stalls: Vec<(f64, f64)>,
    protect: sender::Protect,
    /// Push-to-talk per press (`--mode ptt-cold|ptt-warm`): the key goes
    /// down LEAD ms before each phrase and up LAG ms after it (negative:
    /// before its end); a cold device needs OPEN ms to open (the first press
    /// of the session FIRST_OPEN ms; FA-2 F10 measured 418 ms here, then
    /// 8-25 ms).
    ptt: [f64; 4],
}

fn usage(msg: &str) -> ! {
    eprintln!("voice_bench: {msg}\n(see the header of examples/voice_bench/main.rs)");
    std::process::exit(2)
}

/// The bench's working directory: `$VOICE_BENCH_DIR`, else `<repo>/target/voice-bench`
/// (venv, assets, out, tmp, build; tools/voice-bench/README.md).
fn bench_dir() -> PathBuf {
    std::env::var_os("VOICE_BENCH_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("..")
                .join("target")
                .join("voice-bench")
        })
}

/// The version string of the libopus this binary linked (`opus_get_version_string`).
fn opus_version() -> String {
    // SAFETY: libopus returns a pointer to a static, NUL-terminated string.
    unsafe { std::ffi::CStr::from_ptr(audiopus::ffi::opus_get_version_string()) }
        .to_string_lossy()
        .into_owned()
}

fn parse_args() -> Args {
    let mut a = Args {
        out: PathBuf::new(),
        input: "clean".into(),
        echo: false,
        speaker: "p232".into(),
        seconds: 60.0,
        seed: 1,
        net: Profile::Clean,
        send_ppm: 0.0,
        recv_ppm: 0.0,
        device: Device::parse("d1024").unwrap(),
        cap_period: 480,
        mode: Mode::Vad,
        ns: true,
        gain: 1.0,
        mic_db: 0.0,
        echo_delay_ms: None,
        echo_gain_db: None,
        rt60: 0.3,
        echo_dev_ppm: 0.0,
        assets: bench_dir().join("assets").join("raw"),
        inject: Vec::new(),
        diag: Default::default(),
        mixer_stalls: Vec::new(),
        protect: Default::default(),
        ptt: [200.0, 200.0, 20.0, 20.0],
    };
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    let val = |i: &mut usize| -> String {
        *i += 1;
        argv.get(*i)
            .cloned()
            .unwrap_or_else(|| usage("missing value"))
    };
    let num = |s: String| -> f64 {
        s.parse()
            .unwrap_or_else(|_| usage(&format!("not a number: {s}")))
    };
    while i < argv.len() {
        match argv[i].as_str() {
            "--out" => a.out = PathBuf::from(val(&mut i)),
            "--input" => a.input = val(&mut i),
            "--synthetic" => a.input = "synthetic".into(),
            "--echo" => a.echo = true,
            "--speaker" => a.speaker = val(&mut i),
            "--seconds" => a.seconds = num(val(&mut i)),
            "--seed" => a.seed = num(val(&mut i)) as u64,
            "--net" => {
                let v = val(&mut i);
                a.net = Profile::parse(&v).unwrap_or_else(|| usage(&format!("unknown net {v}")))
            }
            "--send-ppm" => a.send_ppm = num(val(&mut i)),
            "--recv-ppm" => a.recv_ppm = num(val(&mut i)),
            "--device" => {
                let v = val(&mut i);
                a.device =
                    Device::parse(&v).unwrap_or_else(|| usage(&format!("unknown device {v}")))
            }
            "--cap-period" => a.cap_period = num(val(&mut i)) as usize,
            "--mode" => {
                let v = val(&mut i);
                a.mode = Mode::parse(&v).unwrap_or_else(|| usage(&format!("unknown mode {v}")))
            }
            "--ns" => a.ns = val(&mut i) != "off",
            "--gain" => a.gain = num(val(&mut i)) as f32,
            "--mic-db" => a.mic_db = num(val(&mut i)),
            "--echo-delay-ms" => a.echo_delay_ms = Some(num(val(&mut i))),
            "--echo-gain-db" => a.echo_gain_db = Some(num(val(&mut i))),
            "--rt60" => a.rt60 = num(val(&mut i)),
            "--echo-dev-ppm" => a.echo_dev_ppm = num(val(&mut i)),
            "--assets" => a.assets = PathBuf::from(val(&mut i)),
            // The jitter mirror's shadow check is gone (the bench runs the
            // real JitterBuffer now); still accepted so old command lines run
            "--no-shadow" => {}
            "--inject" => {
                for item in val(&mut i).split(',') {
                    let (k, v) = item
                        .split_once(':')
                        .unwrap_or_else(|| usage("inject kind:value"));
                    a.inject.push((k.to_string(), num(v.to_string())));
                }
            }
            "--diag" => {
                for item in val(&mut i).split(',') {
                    match item {
                        "no-dtx" => a.diag.no_dtx = true,
                        "no-aec" => a.diag.no_aec = true,
                        "no-fec" => a.diag.no_fec = true,
                        other => usage(&format!("unknown diag {other}")),
                    }
                }
            }
            "--mixer-stall" => {
                // B3 negative control: START_S:LEN_MS[,START_S:LEN_MS...]
                for item in val(&mut i).split(',') {
                    let (t, ms) = item
                        .split_once(':')
                        .unwrap_or_else(|| usage("--mixer-stall START_S:LEN_MS"));
                    a.mixer_stalls
                        .push((num(t.to_string()), num(ms.to_string())));
                }
            }
            "--protect" => {
                let v = val(&mut i);
                a.protect = sender::Protect::parse(&v)
                    .unwrap_or_else(|| usage(&format!("unknown --protect {v}")));
            }
            "--ptt" => {
                let v: Vec<f64> = val(&mut i).split(',').map(|x| num(x.to_string())).collect();
                if v.len() < 2 || v.len() > 4 {
                    usage("--ptt LEAD_MS,LAG_MS[,OPEN_MS[,FIRST_OPEN_MS]]");
                }
                a.ptt[..v.len()].copy_from_slice(&v);
                if v.len() == 3 {
                    a.ptt[3] = v[2];
                }
            }
            "--aec-probe" => {}
            "--opus-version" => {
                println!("{}", opus_version());
                std::process::exit(0)
            }
            "-h" | "--help" => usage("help"),
            other => usage(&format!("unknown argument {other}")),
        }
        i += 1;
    }
    if a.out.as_os_str().is_empty() {
        usage("--out DIR is required");
    }
    a
}

/// One sender → network → receiver path, simulated in virtual time.
struct LinkCfg<'a> {
    mic: &'a [f32],
    mode: Mode,
    ns: bool,
    gain: f32,
    cap_period: usize,
    send_ppm: f64,
    net: Profile,
    net_seed: u64,
    device: Device,
    recv_ppm: f64,
    /// Sender stops (PTT release) here; the run goes on to `end_ns`.
    talk_end_ns: u64,
    end_ns: u64,
    sched_seed: u64,
    /// Echo-reference pushes to replay into the sender's reference, in time.
    replay: Option<&'a [(u64, usize, Vec<f32>)]>,
    log_reference: bool,
    record_sender: bool,
    diag: sender::Diag,
    mixer_stalls: &'a [(f64, f64)],
    protect: &'a sender::Protect,
    /// Push-to-talk per press: (time, down) in order (sender.rs `key`).
    keys: &'a [(u64, bool)],
}

/// When the modelled relay's loss summary reaches the sender, after the
/// second it counts (`--protect auto`).
const SUMMARY_DELAY_NS: u64 = 60_000_000;

struct LinkOut {
    rx: Receiver,
    tx: Sender,
    net: Net,
    sent_seq: u32,
    reference: Arc<EchoReference>,
}

fn run_link(cfg: LinkCfg) -> LinkOut {
    let time = Rc::new(Cell::new(0u64));
    let clock = VClock::new(time.clone());
    // The echo reference stamps pushes and takes with the virtual time
    let vtime = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let reference = Arc::new(EchoReference::with_clock(Arc::new(util::SyncClock::new(
        vtime.clone(),
    ))));
    reference.clear(); // capture start (spawn_capture_encode_task)
    let mut tx = Sender::new(
        cfg.mode,
        cfg.ns,
        cfg.gain,
        cfg.record_sender,
        cfg.diag,
        cfg.protect,
        reference.clone(),
    );
    // `--protect auto`: the app's policy, fed once a second by the link's
    // loss in that second as a relay would count it, 60 ms late
    let auto = match cfg.protect {
        sender::Protect::Auto(h) => Some(h.clone()),
        _ => None,
    };
    let mut policy = voipc_audio::encoder::ProtectionPolicy::default();
    let mut k_sum = 1u64;
    let mut counted = (0u64, 0u64);
    let mut net = Net::new(cfg.net, cfg.net_seed, cfg.end_ns);
    let rx_clock = clock.clone();
    let mut rx = Receiver::new(cfg.device.clone(), clock, cfg.log_reference);
    rx.no_fec = cfg.diag.no_fec;
    rx.mixer_stalls = cfg
        .mixer_stalls
        .iter()
        .map(|&(t, ms)| ((t * NS_PER_S) as u64, ((t + ms / 1000.0) * NS_PER_S) as u64))
        .collect();
    let mut sched = Rng::new(cfg.sched_seed);

    let cap_rate = FS as f64 * (1.0 + cfg.send_ppm * 1e-6);
    let dev_rate = cfg.device.rate as f64 * (1.0 + cfg.recv_ppm * 1e-6);
    // Push-to-talk per press delivers a callback once its last sample is
    // captured (the capture-time gate needs a causal device); the other
    // modes keep the matrix's timing
    let causal = if cfg.mode.presses() { 1.0 } else { 0.0 };
    let cap_t = |k: u64| {
        ((k as f64 + causal) * cfg.cap_period as f64 / cap_rate * NS_PER_S) as u64 + 370_000
    };
    let mut key_i = 0usize;
    // callback k ≥ 1 comes when the device has played k periods
    let dev_t = |k: u64| (k as f64 * cfg.device.period as f64 / dev_rate * NS_PER_S) as u64;

    // (arrival, order, packet)
    type Heap = BinaryHeap<Reverse<(u64, u64, Option<(u32, Vec<u8>)>)>>;
    let mut packets: Heap = BinaryHeap::new();
    let mut order = 0u64;
    let mut send = |net: &mut Net, packets: &mut Heap, t: u64, p: Packet| {
        if let Some(at) = net.deliver(t) {
            order += 1;
            let item = match p {
                Packet::Voice { seq, data } => Some((seq, data)),
                Packet::Eot => None,
            };
            packets.push(Reverse((at, order, item)));
        }
    };

    let mut k_cap = 0u64;
    let mut next_poll = 0u64;
    let mut talking = true;
    let mut k_dev = 0u64;
    let mut replay_i = 0usize;
    let replay = cfg.replay.unwrap_or(&[]);

    // The stream opens at t = 0 and the device asks for its first buffer
    rx.open();
    rx.on_callback(cfg.device.first);
    k_dev += 1;

    loop {
        let t_cap = if talking { cap_t(k_cap) } else { u64::MAX };
        let t_poll = if talking { next_poll } else { u64::MAX };
        let t_pkt = packets.peek().map_or(u64::MAX, |Reverse((t, _, _))| *t);
        let t_rep = replay.get(replay_i).map_or(u64::MAX, |(t, _, _)| *t);
        let t_dev = dev_t(k_dev);
        let t_sum = if auto.is_some() {
            k_sum * 1_000_000_000 + SUMMARY_DELAY_NS
        } else {
            u64::MAX
        };
        let t_key = cfg.keys.get(key_i).map_or(u64::MAX, |k| k.0);
        // Ties: capture callback, capture thread, network, reference, device,
        // summary, the push-to-talk key
        let cands = [t_cap, t_poll, t_pkt, t_rep, t_dev, t_sum, t_key];
        let (which, &t) = cands
            .iter()
            .enumerate()
            .min_by_key(|(i, t)| (**t, *i))
            .unwrap();
        if talking && t >= cfg.talk_end_ns {
            // Release / stop talking
            talking = false;
            time.set(cfg.talk_end_ns);
            vtime.store(cfg.talk_end_ns, std::sync::atomic::Ordering::Relaxed);
            if let Some(p) = tx.release() {
                send(&mut net, &mut packets, cfg.talk_end_ns, p);
            }
            continue;
        }
        if t > cfg.end_ns {
            break;
        }
        time.set(t);
        vtime.store(t, std::sync::atomic::Ordering::Relaxed);
        match which {
            0 => {
                let a = (k_cap as usize * cfg.cap_period).min(cfg.mic.len());
                let b = ((k_cap as usize + 1) * cfg.cap_period).min(cfg.mic.len());
                let mut chunk = cfg.mic[a..b].to_vec();
                chunk.resize(cfg.cap_period, 0.0);
                let first_ns = (k_cap as f64 * cfg.cap_period as f64 / cap_rate * NS_PER_S) as u64;
                tx.capture_callback_at(&chunk, a as u64, first_ns);
                k_cap += 1;
            }
            1 => {
                for p in tx.poll() {
                    send(&mut net, &mut packets, t, p);
                }
                // thread::sleep(CAPTURE_POLL) overshoots by a little
                next_poll = t
                    + voipc_audio::voice_send::CAPTURE_POLL.as_nanos() as u64
                    + sched.int(50_000, 500_000) as u64;
            }
            2 => {
                let Reverse((_, _, item)) = packets.pop().unwrap();
                match item {
                    Some((seq, data)) => rx.on_voice(SESSION, seq, data),
                    None => rx.on_eot(SESSION),
                }
            }
            3 => {
                let (_, queued, played) = &replay[replay_i];
                reference.push_stereo_queued(played, *queued);
                replay_i += 1;
            }
            4 => {
                rx.on_callback(cfg.device.period);
                k_dev += 1;
            }
            5 => {
                // The second just counted (a relay counts what it saw; the
                // bench's one hop stands for the talker's uplink)
                let (sent, lost) = (net.sent - counted.0, net.lost - counted.1);
                counted = (net.sent, net.lost);
                let now = rx_clock.now();
                match (lost * 1000).checked_div(sent) {
                    Some(permille) => {
                        let report = voipc_audio::encoder::LossReport {
                            uplink_permille: permille.min(1000) as u16,
                            listeners: 1,
                            ..Default::default()
                        };
                        policy.report(&report, now);
                    }
                    None => {
                        policy.settle(now);
                    }
                }
                if let Some(h) = &auto {
                    h.set(policy.step());
                }
                k_sum += 1;
            }
            _ => {
                for p in tx.key(cfg.keys[key_i].1, t) {
                    send(&mut net, &mut packets, t, p);
                }
                key_i += 1;
            }
        }
    }
    let sent_seq = tx.sequence();
    LinkOut {
        rx,
        tx,
        net,
        sent_seq,
        reference,
    }
}

fn to_48k(x: &[f32], rate: u32) -> Vec<f32> {
    if rate == 48_000 {
        return x.to_vec();
    }
    let mut r = voipc_audio::resample::Resampler::new(rate, 48_000);
    let mut out = Vec::new();
    for c in x.chunks(441) {
        r.process(c, &mut out);
    }
    out
}

fn main() {
    let a = parse_args();
    std::fs::create_dir_all(&a.out).expect("create --out");
    let mut rng = Rng::new(a.seed);
    let wall = std::time::Instant::now();

    // ── the near-end talker ──────────────────────────────────────────────
    let mut track_rng = rng.fork(1);
    let lead_in = 1.0;
    let mut track: Track = match a.input.as_str() {
        "clean" | "noisy" => tracks::conversation(
            &a.assets,
            &a.speaker,
            a.seconds,
            a.input == "noisy",
            &mut track_rng,
            lead_in,
        )
        .unwrap_or_else(|e| usage(&e)),
        "synthetic" => tracks::synthetic(a.seconds, &mut track_rng, lead_in),
        other => usage(&format!("unknown input {other}")),
    };
    if a.echo {
        // The far end talks alone for the first 12 s
        track = tracks::delayed(track, 12.0);
    }
    // Onset-cut injection (negative control): the sender loses the first
    // MS ms of every phrase
    let mut injected: Vec<(u64, String)> = Vec::new();
    if let Some(&(_, ms)) = a.inject.iter().find(|(k, _)| k == "onset") {
        // From the phrase's speech onset (the scorer's rule: first 5 ms frame
        // of a sustained run within 30 dB of the phrase peak and over
        // -45 dBFS, on a 100 Hz high-passed copy), not from the phrase
        // edge, which is mostly the trim margin
        let n = (ms / 1000.0 * FS as f64) as usize;
        let hp = util::highpass100(&track.clean);
        for p in &track.phrases {
            let lv: Vec<f32> = hp[p.start..p.end].chunks(240).map(util::level_db).collect();
            let peak = lv.iter().cloned().fold(-200.0f32, f32::max);
            let thr = (peak - 30.0).max(-45.0);
            let Some(k) = (0..lv.len()).find(|&k| {
                lv[k] >= thr
                    && lv[k..(k + 4).min(lv.len())]
                        .iter()
                        .filter(|&&l| l >= thr)
                        .count()
                        >= 3
            }) else {
                continue;
            };
            let on = p.start + k * 240;
            for s in &mut track.mic[on..(on + n).min(p.end)] {
                *s = 0.0;
            }
            injected.push((on as u64, "inj_onset".into()));
        }
    }

    // `--aec-probe`: only the real EchoCanceller over the mic track, with an
    // empty reference (what the app has while nobody else talks), 960-sample
    // frames as the capture loop calls it. Writes probe.wav and exits.
    if std::env::args().any(|x| x == "--aec-probe") {
        let reference = EchoReference::default();
        let mut aec = voipc_audio::echo::EchoCanceller::new();
        let mut x = track.mic.clone();
        for f in x.as_chunks_mut::<960>().0 {
            aec.process(&reference, f);
        }
        write_wav(&a.out.join("probe.wav"), &x, 48_000, true).unwrap();
        write_wav(&a.out.join("ref.wav"), &track.clean, 48_000, true).unwrap();
        return;
    }
    let talk_end = track.clean.len() as f64 / FS as f64;
    let end = talk_end + 1.5;
    let talk_end_ns = (talk_end * NS_PER_S) as u64;
    let end_ns = (end * NS_PER_S) as u64;

    // ── echo scene, pass 1: the far end as the near end plays it ─────────
    let mut mic = track.mic.clone();
    let mut echo_info = serde_json::Value::Null;
    let mut echo_only: Vec<f32> = Vec::new();
    let mut ref_log: Option<Vec<(u64, usize, Vec<f32>)>> = None;
    if a.echo {
        if a.device.rate != 48_000 {
            usage("echo scenes need a 48 kHz device");
        }
        let other = if a.speaker == "p232" { "p257" } else { "p232" };
        let mut far_rng = rng.fork(2);
        let far = match a.input.as_str() {
            "synthetic" => tracks::synthetic(a.seconds, &mut far_rng, 0.5),
            _ => tracks::conversation(&a.assets, other, a.seconds, false, &mut far_rng, 0.5)
                .unwrap_or_else(|e| usage(&e)),
        };
        let mut er = rng.fork(3);
        let delay_ms = a
            .echo_delay_ms
            .unwrap_or_else(|| er.range(40.0, 200.0).round());
        let gain_db = a
            .echo_gain_db
            .unwrap_or_else(|| er.range(-12.0, -6.0).round());
        let rir = tracks::room_impulse(a.rt60, gain_db, &mut er);
        // The far end is the same in every echo scene: a VAD sender with
        // NS, whatever the near end's own settings, so near-end variants
        // face the identical echo
        let pass1 = run_link(LinkCfg {
            mic: &far.mic,
            mode: Mode::Vad,
            ns: true,
            gain: 1.0,
            cap_period: a.cap_period,
            send_ppm: 0.0,
            net: Profile::Clean,
            net_seed: a.seed ^ 0xFA4,
            device: a.device.clone(),
            recv_ppm: a.echo_dev_ppm,
            talk_end_ns,
            end_ns,
            sched_seed: a.seed ^ 0x51,
            replay: None,
            log_reference: true,
            record_sender: false,
            diag: Default::default(),
            mixer_stalls: &[],
            protect: &sender::Protect::Off,
            keys: &[],
        });
        let played = pass1.rx.out.clone();
        let z = util::convolve(&played, &rir);
        // The near-end microphone hears the room `delay_ms` after the
        // device took the sample; the mic and the speaker run on their own
        // clocks (send-ppm vs echo-dev-ppm).
        let play_rate = FS as f64 * (1.0 + a.echo_dev_ppm * 1e-6);
        let mic_rate = FS as f64 * (1.0 + a.send_ppm * 1e-6);
        echo_only = (0..mic.len())
            .map(|n| {
                let t = n as f64 / mic_rate - delay_ms / 1000.0;
                util::interp(&z, t * play_rate)
            })
            .collect();
        for (m, e) in mic.iter_mut().zip(&echo_only) {
            *m += *e;
        }
        ref_log = pass1.rx.ref_log;
        echo_info = json!({
            "far_speaker": other,
            "delay_ms": delay_ms,
            "gain_db": gain_db,
            "rt60_s": a.rt60,
            "play_ppm": a.echo_dev_ppm,
            "mic_ppm": a.send_ppm,
            "near_silent_until_s": 12.0,
            "far_phrases": far.phrases.iter().map(|p| [p.start, p.end]).collect::<Vec<_>>(),
            "far_underruns": pass1.rx.c.underrun_partial + pass1.rx.c.underrun_empty,
        });
    }

    if a.mic_db != 0.0 {
        let k = 10f64.powf(a.mic_db / 20.0) as f32;
        for s in &mut mic {
            *s *= k;
        }
    }

    // ── push-to-talk per press: one press per phrase ─────────────────────
    let mut presses: Vec<(u64, u64)> = Vec::new();
    if a.mode.presses() {
        let [lead, lag, _, _] = a.ptt;
        for p in &track.phrases {
            let d = ((p.start as f64 / FS as f64 - lead / 1000.0).max(0.0) * NS_PER_S) as u64;
            let u = ((p.end as f64 / FS as f64 + lag / 1000.0).max(0.0) * NS_PER_S) as u64;
            match presses.last_mut() {
                Some(last) if d <= last.1 => last.1 = last.1.max(u),
                _ => presses.push((d, u.max(d))),
            }
        }
    }
    let mut keys: Vec<(u64, bool)> = Vec::new();
    for (i, &(d, u)) in presses.iter().enumerate() {
        if a.mode == Mode::PttWarm {
            keys.push((d, true));
        } else {
            // cold: the device opens `open` ms after the press, if the key
            // is still down by then
            let open = a.ptt[if i == 0 { 3 } else { 2 }];
            let at = d + (open / 1000.0 * NS_PER_S) as u64;
            if at < u {
                keys.push((at, true));
            }
        }
        keys.push((u, false));
    }

    // ── the link under test ──────────────────────────────────────────────
    let link = run_link(LinkCfg {
        mic: &mic,
        mode: a.mode,
        ns: a.ns,
        gain: a.gain,
        cap_period: a.cap_period,
        send_ppm: a.send_ppm,
        net: a.net,
        net_seed: a.seed ^ 0x7E7,
        device: a.device.clone(),
        recv_ppm: a.recv_ppm,
        talk_end_ns,
        end_ns,
        sched_seed: a.seed ^ 0x5C,
        replay: ref_log.as_deref(),
        log_reference: false,
        record_sender: a.echo,
        diag: a.diag,
        mixer_stalls: &a.mixer_stalls,
        protect: &a.protect,
        keys: &keys,
    });

    // ── outputs ──────────────────────────────────────────────────────────
    let rate = a.device.rate;
    let mut out = to_48k(&link.rx.out, rate);
    let scale = 48_000.0 / rate as f64;
    let mut marks: Vec<(u64, String)> = link
        .rx
        .marks
        .iter()
        .map(|&(i, k)| ((i as f64 * scale) as u64, k.to_string()))
        .collect();

    // Output-side injections (negative controls), placed where the output
    // carries sound
    let mut irng = rng.fork(4);
    let loud: Vec<usize> = out
        .chunks(480)
        .enumerate()
        .filter(|(_, c)| util::level_db(c) > -35.0)
        .map(|(i, _)| i * 480)
        .collect();
    for (kind, n) in &a.inject {
        if loud.is_empty() {
            break;
        }
        for _ in 0..*n as usize {
            let at = loud[irng.int(0, loud.len() as i64 - 1) as usize] + irng.int(0, 479) as usize;
            match kind.as_str() {
                "gap" => {
                    // 10 ms hard dropout, no fades
                    let e = (at + 480).min(out.len());
                    for s in &mut out[at..e] {
                        *s = 0.0;
                    }
                    marks.push((at as u64, "inj_gap".into()));
                }
                "click" => {
                    // a single-sample step of 0.3
                    if at < out.len() {
                        out[at] += 0.3;
                    }
                    marks.push((at as u64, "inj_click".into()));
                }
                "clip" => {
                    // 100 ms driven 12 dB into a hard clip
                    let e = (at + 4800).min(out.len());
                    for s in &mut out[at..e] {
                        *s = (*s * 4.0).clamp(-1.0, 1.0);
                    }
                    marks.push((at as u64, "inj_clip".into()));
                }
                _ => {}
            }
        }
    }
    marks.extend(injected);
    marks.sort();

    write_wav(&a.out.join("out.wav"), &out, 48_000, true).expect("write out.wav");
    write_wav(&a.out.join("ref.wav"), &track.clean, 48_000, true).expect("write ref.wav");
    if a.echo {
        write_wav(&a.out.join("mic.wav"), &mic, 48_000, true).unwrap();
        write_wav(&a.out.join("echo.wav"), &echo_only, 48_000, true).unwrap();
        write_wav(&a.out.join("aec.wav"), &link.tx.aec_out, 48_000, true).unwrap();
        write_wav(&a.out.join("sent.wav"), &link.tx.sent, 48_000, true).unwrap();
    }

    let rx = &link.rx;
    let s = &link.tx.c;
    let jc = &rx.jitter_counters;
    // The echo reference's counts (the link under test)
    let rs = link.reference.stats();
    let counters = json!({
        "bench": "voice_bench",
        "drives": "product code (voipc-audio voice_send, voice_mix, capture::push_input, playback::fill_output)",
        "crypto": "skipped between the simulated ends (AES-GCM is bit-exact)",
        "args": {
            "input": a.input, "echo": a.echo, "speaker": a.speaker, "seconds": a.seconds,
            "seed": a.seed, "net": a.net.name(), "send_ppm": a.send_ppm, "recv_ppm": a.recv_ppm,
            "device": a.device.name, "device_rate": a.device.rate, "device_period": a.device.period,
            "device_first": a.device.first, "cap_period": a.cap_period, "mode": a.mode.name(),
            "ns": a.ns, "gain": a.gain, "mic_db": a.mic_db,
            "diag": {"no_dtx": a.diag.no_dtx, "no_aec": a.diag.no_aec, "no_fec": a.diag.no_fec},
            "protect": a.protect.name(),
            "mixer_stalls": a.mixer_stalls.iter().map(|(t, ms)| json!([t, ms])).collect::<Vec<_>>(),
            "echo_dev_ppm": a.echo_dev_ppm, "echo_delay_ms": a.echo_delay_ms, "echo_gain_db": a.echo_gain_db,
            "inject": a.inject.iter().map(|(k, v)| format!("{k}:{v}")).collect::<Vec<_>>(),
        },
        "echo": echo_info,
        "echo_reference": {"zero_filled": rs.zero_filled, "dropped": rs.dropped,
                            "cap_drops": rs.cap_drops, "drift_ppm": rs.drift_ppm,
                            "steps": rs.steps},
        "sender": {
            "frames_processed": s.frames_processed, "frames_sent": s.frames_sent, "eots": s.eots,
            "vad_opens": s.vad_opens, "vad_closes": s.vad_closes,
            "capture_overflow_samples": s.capture_overflow_samples,
            "input_over_full_scale": s.input_over_full_scale,
            "mic_limiter_frames": s.mic_limiter_frames, "bytes": s.bytes,
            "avg_packet_bytes": if s.frames_sent > 0 { s.bytes as f64 / s.frames_sent as f64 } else { 0.0 },
            "dtx_packets": s.dtx_packets, "encode_errors": s.encode_errors,
            "protected_packets": s.dred_packets,
            "packet_sizes": s.sizes.iter().map(|(k, v)| (k.to_string(), json!(v))).collect::<serde_json::Map<_, _>>(),
            "last_sequence": link.sent_seq,
            "ptt": {"lead_ms": a.ptt[0], "lag_ms": a.ptt[1], "open_ms": a.ptt[2],
                    "first_open_ms": a.ptt[3], "presses": presses.len(),
                    "chains": s.chains, "presses_unopened": s.presses_unopened},
        },
        "network": {
            "profile": a.net.name(), "sent": link.net.sent, "lost": link.net.lost,
            "loss_pct": if link.net.sent > 0 { 100.0 * link.net.lost as f64 / link.net.sent as f64 } else { 0.0 },
            "reordered": link.net.reordered, "held_by_stall": link.net.stalled,
            "stall_windows_ms": link.net.stall_windows_ms(),
        },
        "receiver": {
            "packets_in": rx.c.packets_in, "eots_in": rx.c.eots_in, "sources_created": rx.c.sources_created,
            "frames_ready": rx.c.frames_ready, "frames_lost": rx.c.frames_lost,
            "fec_frames": rx.c.fec, "dred_frames": rx.c.dred, "plc_frames": rx.c.plc_gap, "stall_plc_frames": rx.c.stall_plc,
            "resync_plc_frames": rx.c.resync_plc, "rebuffers": rx.c.rebuffers, "eot_resets": rx.c.eot_resets,
            "sheds": rx.c.sheds, "shed_kept_second": rx.c.shed_kept_second,
            "decode_errors": rx.c.decode_errors, "mixed_frames": rx.c.mixed_frames,
            "late_discards": jc.late_discards, "late_resyncs": jc.late_resyncs,
            "overflow_evictions": jc.overflow_evictions, "target_grows": jc.grows,
            "target_decays": jc.decays,
            "jitter_target_frames": rx.jitter_target.json(),
            "jitter_target_per_s": rx.jitter_target_per_s.iter().map(|v| if v.is_nan() { serde_json::Value::Null } else { json!((v * 100.0).round() / 100.0) }).collect::<Vec<_>>(),
            "jitter_depth_frames": rx.jitter_len.json(),
        },
        "playback": {
            "callbacks": rx.c.callbacks,
            "underrun_partial": rx.c.underrun_partial, "underrun_empty": rx.c.underrun_empty,
            "underrun_audible": rx.c.underrun_audible,
            "underrun_warn_seconds": rx.c.underrun_warn_seconds,
            "cushion_ms": rx.cushion_ms.json(), "ring_fill_ms_at_callback": rx.ring_ms.json(),
            "clipped_out_samples": rx.c.clipped_out_samples, "ring_push_short": rx.c.ring_push_short,
            "mixer_stalled_callbacks": rx.mixer_stalled_callbacks,
        },
        "out_seconds": out.len() as f64 / 48_000.0,
        "wall_seconds": wall.elapsed().as_secs_f64(),
    });
    let timeline = json!({
        "fs": 48_000,
        "phrases": track.phrases.iter().map(|p| [p.start, p.end]).collect::<Vec<_>>(),
        "clips": track.clips,
        "marks": marks.iter().map(|(i, k)| json!([i, k])).collect::<Vec<_>>(),
    });
    std::fs::write(
        a.out.join("counters.json"),
        serde_json::to_string_pretty(&counters).unwrap(),
    )
    .unwrap();
    // What this run linked and how it was asked for (run.sh sets VB_OPUS_LINK)
    let manifest = json!({
        "opus_version": opus_version(),
        "opus_link": std::env::var("VB_OPUS_LINK").unwrap_or_else(|_| "unknown (built outside run.sh)".into()),
        "argv": std::env::args().skip(1).collect::<Vec<_>>(),
    });
    std::fs::write(
        a.out.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(
        a.out.join("timeline.json"),
        serde_json::to_string(&timeline).unwrap(),
    )
    .unwrap();
    eprintln!(
        "voice_bench: {} {} {} {} {}: {:.1}s sim in {:.2}s; underruns {}+{} (audible {}), fec {} plc {} stall {} sheds {}",
        a.input,
        a.net.name(),
        a.device.name,
        a.mode.name(),
        if a.echo { "echo" } else { "-" },
        end,
        wall.elapsed().as_secs_f64(),
        rx.c.underrun_partial,
        rx.c.underrun_empty,
        rx.c.underrun_audible,
        rx.c.fec,
        rx.c.plc_gap,
        rx.c.stall_plc,
        rx.c.sheds,
    );
}
