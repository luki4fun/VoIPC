//! queue_bench — voice_bench (examples/voice_bench/main.rs, copied with the
//! changes below; its modules are used unchanged) with the transport's send
//! queues modelled (queue.rs: `--net upstall|tunnelstall`, `--send-buffer
//! BYTES`, `--lane-age-ms MS`) and the connection bars' 2 s windows: every
//! 2 s of virtual time the receiver's counters are read as the app polls
//! them, and counters.json gets `bars` (each window and the colour the bars
//! showed before 1.15.0 and show now). 1.15.0 T1.4 / T3.5. `--sizes` writes
//! sizes.csv (every voice packet's Opus length as the sender made it, for
//! tools/voice-bench/size_channel.py) and `--lead-in S` moves the talk
//! against the frame grid (T3.2's size side-channel proof); `--protect`
//! as voice_bench's (T3.3's: the burst-protection step's sizes).
//!
//! No echo scenes here (`--echo`, `--aec-probe`: run voice_bench): the echo
//! pass is where voice_bench's main changes most, and a copy of it would
//! break on every such change. The shared modules are voice_bench's own,
//! so what only voice_bench uses of them is allowed to go unused here.
//!
//! The rest is voice_bench's header:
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
//!     [--cap-period 480] [--mode vad|always|ptt-held] [--ns on|off]
//!     [--gain 1.0] [--echo-delay-ms R] [--echo-gain-db R] [--rt60 0.3]
//!     [--echo-dev-ppm 0] [--assets DIR]
//!     [--inject gap:N,click:N,clip:N,onset:MS]   (negative controls)
//!     [--diag no-dtx,no-aec,no-fec]   (what-ifs, NOT the product: see sender.rs)
//!     [--mixer-stall START_S:LEN_MS,...]   (B3 control: the mixer misses
//!     its wakes for LEN_MS from START_S; the device drains the ring)
//!   voice_bench --opus-version   (prints the linked libopus's version string)
//!
//! Writes out.wav (device output, mono, float32, 48 kHz), ref.wav (the
//! clean near-end talker as captured, not shifted), counters.json,
//! timeline.json (phrases, event marks), manifest.json (the linked libopus's
//! version string, the arguments), and for echo scenes mic.wav,
//! echo.wav, aec.wav, sent.wav.

#[allow(dead_code)]
#[path = "../voice_bench/netsim.rs"]
mod netsim;
mod queue;
#[allow(dead_code)]
#[path = "../voice_bench/receiver.rs"]
mod receiver;
#[allow(dead_code)]
#[path = "../voice_bench/sender.rs"]
mod sender;
#[allow(dead_code)]
#[path = "../voice_bench/tracks.rs"]
mod tracks;
#[allow(dead_code)]
#[path = "../voice_bench/util.rs"]
mod util;

use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use serde_json::json;
use voipc_audio::echo::EchoReference;

use netsim::Profile;
use queue::{QNet, QProfile, Queues};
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
    net: QProfile,
    queues: Queues,
    sizes: bool,
    protect: sender::Protect,
    lead_in: f64,
    send_ppm: f64,
    recv_ppm: f64,
    device: Device,
    cap_period: usize,
    mode: Mode,
    ns: bool,
    gain: f32,
    echo_delay_ms: Option<f64>,
    echo_gain_db: Option<f64>,
    rt60: f64,
    echo_dev_ppm: f64,
    assets: PathBuf,
    inject: Vec<(String, f64)>,
    diag: sender::Diag,
    /// B3 control: mixer stalls (start s, length ms), see receiver.rs.
    mixer_stalls: Vec<(f64, f64)>,
}

fn usage(msg: &str) -> ! {
    eprintln!("queue_bench: {msg}\n(see the header of examples/queue_bench/main.rs)");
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
        net: QProfile::Base(Profile::Clean),
        // Before 1.15.0: quinn's buffer 64 KiB, no lane age
        queues: Queues {
            send_buffer: 64 * 1024,
            lane_age_ms: None,
        },
        sizes: false,
        protect: Default::default(),
        lead_in: 1.0,
        send_ppm: 0.0,
        recv_ppm: 0.0,
        device: Device::parse("d1024").unwrap(),
        cap_period: 480,
        mode: Mode::Vad,
        ns: true,
        gain: 1.0,
        echo_delay_ms: None,
        echo_gain_db: None,
        rt60: 0.3,
        echo_dev_ppm: 0.0,
        assets: bench_dir().join("assets").join("raw"),
        inject: Vec::new(),
        diag: Default::default(),
        mixer_stalls: Vec::new(),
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
            "--echo" => usage("no echo scenes in queue_bench: run voice_bench"),
            "--speaker" => a.speaker = val(&mut i),
            "--seconds" => a.seconds = num(val(&mut i)),
            "--seed" => a.seed = num(val(&mut i)) as u64,
            "--net" => {
                let v = val(&mut i);
                a.net = QProfile::parse(&v).unwrap_or_else(|| usage(&format!("unknown net {v}")))
            }
            "--send-buffer" => a.queues.send_buffer = num(val(&mut i)) as usize,
            "--lane-age-ms" => a.queues.lane_age_ms = Some(num(val(&mut i))),
            "--sizes" => a.sizes = true,
            "--protect" => {
                let v = val(&mut i);
                a.protect = sender::Protect::parse(&v)
                    .unwrap_or_else(|| usage(&format!("unknown --protect {v}")));
            }
            "--lead-in" => a.lead_in = num(val(&mut i)),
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
            "--aec-probe" => usage("no --aec-probe in queue_bench: run voice_bench"),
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
    net: QProfile,
    queues: Queues,
    net_seed: u64,
    device: Device,
    recv_ppm: f64,
    /// Sender stops (PTT release) here; the run goes on to `end_ns`.
    talk_end_ns: u64,
    end_ns: u64,
    sched_seed: u64,
    log_reference: bool,
    record_sender: bool,
    diag: sender::Diag,
    protect: &'a sender::Protect,
    mixer_stalls: &'a [(f64, f64)],
}

struct LinkOut {
    rx: Receiver,
    tx: Sender,
    net: QNet,
    sent_seq: u32,
    /// The receiver's counters every 2 s, as the app polls them: [frames
    /// ready, FEC-rebuilt, PLC of a gap, stall PLC, resync PLC], cumulative.
    windows: Vec<[u64; 5]>,
    /// Every voice packet sent: (sequence, send time ns, Opus bytes).
    sizes: Vec<(u32, u64, usize)>,
}

fn run_link(cfg: LinkCfg) -> LinkOut {
    let time = Rc::new(Cell::new(0u64));
    let clock = VClock::new(time.clone());
    let reference = Arc::new(EchoReference::default());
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
    let mut net = QNet::new(cfg.net, cfg.net_seed, cfg.end_ns, cfg.queues);
    let mut windows: Vec<[u64; 5]> = Vec::new();
    let mut sizes: Vec<(u32, u64, usize)> = Vec::new();
    let mut next_window = 2 * NS_PER_S as u64;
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
    let cap_t = |k: u64| (k as f64 * cfg.cap_period as f64 / cap_rate * NS_PER_S) as u64 + 370_000;
    // callback k ≥ 1 comes when the device has played k periods
    let dev_t = |k: u64| (k as f64 * cfg.device.period as f64 / dev_rate * NS_PER_S) as u64;

    // (arrival, order, packet)
    type Heap = BinaryHeap<Reverse<(u64, u64, Option<(u32, Vec<u8>)>)>>;
    let mut packets: Heap = BinaryHeap::new();
    let mut order = 0u64;
    let mut send = |net: &mut QNet, packets: &mut Heap, t: u64, p: Packet| {
        if let Packet::Voice { seq, data } = &p {
            sizes.push((*seq, t, data.len()));
        }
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

    // The stream opens at t = 0 and the device asks for its first buffer
    rx.open();
    rx.on_callback(cfg.device.first);
    k_dev += 1;

    loop {
        let t_cap = if talking { cap_t(k_cap) } else { u64::MAX };
        let t_poll = if talking { next_poll } else { u64::MAX };
        let t_pkt = packets.peek().map_or(u64::MAX, |Reverse((t, _, _))| *t);
        let t_dev = dev_t(k_dev);
        // Ties: capture callback, capture thread, network, device (voice_bench
        // has the echo reference's replay before the device; never due here)
        let cands = [t_cap, t_poll, t_pkt, t_dev];
        let (which, &t) = cands
            .iter()
            .enumerate()
            .min_by_key(|(i, t)| (**t, *i))
            .unwrap();
        if talking && t >= cfg.talk_end_ns {
            // Release / stop talking
            talking = false;
            time.set(cfg.talk_end_ns);
            if let Some(p) = tx.release() {
                send(&mut net, &mut packets, cfg.talk_end_ns, p);
            }
            continue;
        }
        if t > cfg.end_ns {
            break;
        }
        while t >= next_window {
            let c = &rx.c;
            windows.push([c.frames_ready, c.fec, c.plc_gap, c.stall_plc, c.resync_plc]);
            next_window += 2 * NS_PER_S as u64;
        }
        time.set(t);
        match which {
            0 => {
                let a = (k_cap as usize * cfg.cap_period).min(cfg.mic.len());
                let b = ((k_cap as usize + 1) * cfg.cap_period).min(cfg.mic.len());
                let mut chunk = cfg.mic[a..b].to_vec();
                chunk.resize(cfg.cap_period, 0.0);
                tx.capture_callback(&chunk);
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
            _ => {
                rx.on_callback(cfg.device.period);
                k_dev += 1;
            }
        }
    }
    let sent_seq = tx.sequence();
    LinkOut {
        rx,
        tx,
        net,
        sent_seq,
        windows,
        sizes,
    }
}

/// The connection bars over the run's 2 s windows: the colour they showed
/// before 1.15.0 (connection-quality.ts then: every lost frame, FEC-rebuilt
/// ones included, over played + lost, rounded; 1 % yellow, 5 % red) and the
/// colour they show now (`judgeWindow`: concealed frames, more than one, over
/// all frames; 1 % yellow, 5 % red). One talker, no screen audio, so voice
/// lanes and all lanes are the same here.
fn bars(cum: &[[u64; 5]]) -> serde_json::Value {
    let mut prev = [0u64; 5];
    let (mut old, mut new) = ([0u32; 3], [0u32; 3]);
    let mut rows = Vec::new();
    for w in cum {
        let d: Vec<u64> = (0..5).map(|k| w[k] - prev[k]).collect();
        prev = *w;
        let (ready, fec, plc, stall, resync) = (d[0], d[1], d[2], d[3], d[4]);
        let lost = fec + plc + stall + resync;
        let frames = ready + lost;
        let colour = |pct: f64, gate: bool| -> usize {
            if !gate {
                0
            } else if pct >= 5.0 {
                2
            } else if pct >= 1.0 {
                1
            } else {
                0
            }
        };
        let old_pct = if frames > 0 {
            (100.0 * lost as f64 / frames as f64).round()
        } else {
            0.0
        };
        let concealed = plc + stall + resync;
        let new_pct = if frames > 0 {
            100.0 * concealed as f64 / frames as f64
        } else {
            0.0
        };
        let o = colour(old_pct, true);
        let n = colour(new_pct, concealed > 1);
        old[o] += 1;
        new[n] += 1;
        rows.push(json!([ready, fec, plc, stall, resync, o, n]));
    }
    json!({
        "windows": rows.len(),
        "columns": ["ready", "fec", "plc_gap", "stall_plc", "resync_plc", "old_colour", "new_colour"],
        "old_good_warn_bad": old,
        "new_good_warn_bad": new,
        "rows": rows,
    })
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
    let lead_in = a.lead_in;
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

    let talk_end = track.clean.len() as f64 / FS as f64;
    let end = talk_end + 1.5;
    let talk_end_ns = (talk_end * NS_PER_S) as u64;
    let end_ns = (end * NS_PER_S) as u64;

    let mic = track.mic.clone();
    let echo_info = serde_json::Value::Null;

    // ── the link under test ──────────────────────────────────────────────
    let link = run_link(LinkCfg {
        mic: &mic,
        mode: a.mode,
        ns: a.ns,
        gain: a.gain,
        cap_period: a.cap_period,
        send_ppm: a.send_ppm,
        net: a.net,
        queues: a.queues,
        net_seed: a.seed ^ 0x7E7,
        device: a.device.clone(),
        recv_ppm: a.recv_ppm,
        talk_end_ns,
        end_ns,
        sched_seed: a.seed ^ 0x5C,
        log_reference: false,
        record_sender: false,
        diag: a.diag,
        mixer_stalls: &a.mixer_stalls,
        protect: &a.protect,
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
    if a.sizes {
        // As FA-3's traces: the level of the 20 ms the packet carries, from the mic track
        let mut csv = String::from("seq,send_ms,opus_bytes,payload_bytes,level_db\n");
        for &(seq, t, len) in &link.sizes {
            let end = ((t as f64 / NS_PER_S * FS as f64) as usize).min(track.mic.len());
            let frame = &track.mic[end.saturating_sub(960)..end];
            csv += &format!(
                "{seq},{:.3},{len},{len},{:.1}\n",
                t as f64 / 1e6,
                util::level_db(frame)
            );
        }
        std::fs::write(a.out.join("sizes.csv"), csv).expect("write sizes.csv");
    }
    write_wav(&a.out.join("ref.wav"), &track.clean, 48_000, true).expect("write ref.wav");

    let rx = &link.rx;
    let s = &link.tx.c;
    let jc = &rx.jitter_counters;
    let counters = json!({
        "bench": "queue_bench",
        "drives": "product code (voipc-audio voice_send, voice_mix, capture::push_input, playback::fill_output)",
        "crypto": "skipped between the simulated ends (AES-GCM is bit-exact)",
        "args": {
            "input": a.input, "echo": a.echo, "speaker": a.speaker, "seconds": a.seconds,
            "seed": a.seed, "net": a.net.name(), "send_ppm": a.send_ppm, "recv_ppm": a.recv_ppm,
            "device": a.device.name, "device_rate": a.device.rate, "device_period": a.device.period,
            "device_first": a.device.first, "cap_period": a.cap_period, "mode": a.mode.name(),
            "ns": a.ns, "gain": a.gain,
            "diag": {"no_dtx": a.diag.no_dtx, "no_aec": a.diag.no_aec, "no_fec": a.diag.no_fec},
            "mixer_stalls": a.mixer_stalls.iter().map(|(t, ms)| json!([t, ms])).collect::<Vec<_>>(),
            "echo_dev_ppm": a.echo_dev_ppm, "echo_delay_ms": a.echo_delay_ms, "echo_gain_db": a.echo_gain_db,
            "inject": a.inject.iter().map(|(k, v)| format!("{k}:{v}")).collect::<Vec<_>>(),
        },
        "echo": echo_info,
        "sender": {
            "frames_processed": s.frames_processed, "frames_sent": s.frames_sent, "eots": s.eots,
            "vad_opens": s.vad_opens, "vad_closes": s.vad_closes,
            "capture_overflow_samples": s.capture_overflow_samples,
            "input_over_full_scale": s.input_over_full_scale,
            "mic_limiter_frames": s.mic_limiter_frames, "bytes": s.bytes,
            "avg_packet_bytes": if s.frames_sent > 0 { s.bytes as f64 / s.frames_sent as f64 } else { 0.0 },
            "dtx_packets": s.dtx_packets, "encode_errors": s.encode_errors,
            "last_sequence": link.sent_seq,
        },
        "network": {
            "profile": a.net.name(), "sent": link.net.sent, "lost": link.net.lost,
            "loss_pct": if link.net.sent > 0 { 100.0 * link.net.lost as f64 / link.net.sent as f64 } else { 0.0 },
            "reordered": link.net.reordered, "held_by_stall": link.net.stalled,
            "stall_windows_ms": link.net.stall_windows_ms(),
            "send_buffer": a.queues.send_buffer, "lane_age_ms": a.queues.lane_age_ms,
            "buffer_dropped": link.net.buffer_dropped, "relay_dropped": link.net.relay_dropped,
            "aged": link.net.aged, "lane_full": link.net.lane_full,
        },
        "bars": bars(&link.windows),
        "receiver": {
            "packets_in": rx.c.packets_in, "eots_in": rx.c.eots_in, "sources_created": rx.c.sources_created,
            "frames_ready": rx.c.frames_ready, "frames_lost": rx.c.frames_lost,
            "fec_frames": rx.c.fec, "plc_frames": rx.c.plc_gap, "stall_plc_frames": rx.c.stall_plc,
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
        "queue_bench: {} {} {} {} {}: {:.1}s sim in {:.2}s; underruns {}+{} (audible {}), fec {} plc {} stall {} sheds {}",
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
