//! dred_cpu: what burst protection costs in CPU (1.15.0, T3.3), on this machine.
//!
//!   dred_cpu [--seconds 60] [--seed 1]
//!
//! The bench's synthetic talker through the app's encoder in each step (per
//! frame: the default step's encode, the DRED step's encode), and on the
//! receiving side what a run of lost frames costs: the DRED parse of the packet
//! behind the run (once per run) and the DRED decode of each lost frame,
//! against the classic concealment and an ordinary decode, and a single lost
//! frame between the runs, which libopus conceals with its neural PLC once a
//! frame was rebuilt from DRED (review F3) and classically otherwise. Prints the median,
//! the 99th percentile and the worst, in microseconds. Wall time on one core,
//! nothing else measured: a phone's numbers need the phone.

#[allow(dead_code)]
#[path = "voice_bench/tracks.rs"]
mod tracks;
#[allow(dead_code)]
#[path = "voice_bench/util.rs"]
mod util;

use std::time::Instant;

use voipc_audio::decoder::Decoder;
use voipc_audio::encoder::{Encoder, Protection};
use voipc_protocol::voice::OPUS_FRAME_SIZE;

fn stats(name: &str, mut us: Vec<f64>) {
    us.sort_by(|a, b| a.total_cmp(b));
    let at = |q: f64| us[((us.len() - 1) as f64 * q) as usize];
    println!(
        "{name:34} n {:6}  median {:7.1} us  p99 {:7.1} us  max {:7.1} us",
        us.len(),
        at(0.5),
        at(0.99),
        us[us.len() - 1]
    );
}

fn timed<T>(f: impl FnOnce() -> T) -> (T, f64) {
    let t = Instant::now();
    let v = f();
    (v, t.elapsed().as_secs_f64() * 1e6)
}

fn main() -> anyhow::Result<()> {
    let mut seconds = 60.0;
    let mut seed = 1u64;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--seconds" => seconds = args.next().unwrap_or_default().parse()?,
            "--seed" => seed = args.next().unwrap_or_default().parse()?,
            other => anyhow::bail!("unknown argument {other}"),
        }
    }
    let track = tracks::synthetic(seconds, &mut util::Rng::new(seed), 0.5);
    let frames: Vec<&[f32]> = track
        .mic
        .as_chunks::<OPUS_FRAME_SIZE>()
        .0
        .iter()
        .map(|f| &f[..])
        .collect();
    println!(
        "{}, {} frames",
        voipc_audio::libopus::version(),
        frames.len()
    );

    let mut packets = std::collections::HashMap::new();
    for step in [Protection::Fec, Protection::Dred] {
        let mut enc = Encoder::new()?;
        enc.set_protection(step)?;
        let mut us = Vec::new();
        let mut out = Vec::new();
        for f in &frames {
            let (p, t) = timed(|| enc.encode(f));
            out.push(p?);
            us.push(t);
        }
        stats(&format!("encode, {step:?} step"), us);
        packets.insert(step, out);
    }

    // The receiving side, on the DRED step's packets: a run of 3 lost frames
    // every 25 frames (the lane parses the packet behind the run once, then
    // rebuilds the two frames LBRR does not reach)
    let p = &packets[&Protection::Dred];
    let (mut decode, mut plc, mut parse, mut rebuild) = (vec![], vec![], vec![], vec![]);
    let (mut single_after, mut single_classic) = (vec![], vec![]);
    let mut dec = Decoder::new()?;
    let mut classic = Decoder::new()?;
    let mut rebuilt = 0;
    let mut runs = 0;
    let mut i = 0;
    while i + 4 < p.len() {
        if i % 25 == 10 {
            runs += 1;
            let after = &p[i + 3];
            let (reach, t) = timed(|| dec.dred_parse(after, 3 * OPUS_FRAME_SIZE as i32));
            parse.push(t);
            let reach = reach?;
            for back in [3, 2] {
                let offset = back * OPUS_FRAME_SIZE as i32;
                if offset <= reach {
                    let (r, t) = timed(|| dec.decode_dred(offset));
                    r?;
                    rebuild.push(t);
                    rebuilt += 1;
                } else {
                    let (r, t) = timed(|| dec.decode_lost());
                    r?;
                    plc.push(t);
                }
                let (r, t) = timed(|| classic.decode_lost());
                r?;
                plc.push(t);
            }
            dec.decode_fec(after)?;
            classic.decode_fec(after)?;
            i += 3;
            continue;
        }
        if i % 25 == 20 {
            // A single lost frame, concealed: no in-band FEC asked for here
            let (r, t) = timed(|| dec.decode_lost());
            r?;
            single_after.push(t);
            let (r, t) = timed(|| classic.decode_lost());
            r?;
            single_classic.push(t);
            i += 1;
            continue;
        }
        let (r, t) = timed(|| dec.decode(&p[i]));
        r?;
        decode.push(t);
        classic.decode(&p[i])?;
        i += 1;
    }
    stats("decode, a packet", decode);
    stats("conceal (PLC), a lost frame", plc);
    stats("DRED parse, once per run", parse);
    stats("DRED decode, a rebuilt frame", rebuild);
    stats("conceal 1 lost, after a DRED frame", single_after);
    stats("conceal 1 lost, no DRED frame yet", single_classic);
    println!(
        "{runs} runs of 3 lost frames, {rebuilt} of their {} older frames rebuilt from DRED",
        2 * runs
    );
    Ok(())
}
