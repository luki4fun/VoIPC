//! dred_dump: voice packets of one protection step, for the decoders that must
//! play them (1.15.0, T3.3). A 1.15 talker on a lossy path sends DRED in its
//! packets; a 1.14 app (crates.io audiopus_sys and its vendored libopus) and
//! the browser (rusty-opus in crates/voipc-opus-wasm) have to play those
//! packets as plain voice. This writes the packets and what the pinned libopus
//! decodes from them, so the other decoders can be compared against it
//! (tools/voice-bench/dred_compat.sh).
//!
//!   dred_dump --out DIR [--step fec|dred] [--seconds 20] [--seed 1]
//!
//! Input: the bench's synthetic talker (no downloaded assets) through the
//! app's encoder in the given step. Writes DIR/packets.bin
//! ([sequence u32 LE][length u16 LE][bytes]...) and DIR/pinned.f32 (the pinned
//! libopus's decode, f32 LE, 48 kHz mono, one frame per packet), and prints
//! the packet lengths and how many carry DRED.

#[allow(dead_code)]
#[path = "voice_bench/tracks.rs"]
mod tracks;
#[allow(dead_code)]
#[path = "voice_bench/util.rs"]
mod util;

use std::path::PathBuf;

use voipc_audio::decoder::Decoder;
use voipc_audio::encoder::{Encoder, Protection};
use voipc_protocol::voice::OPUS_FRAME_SIZE;

fn main() -> anyhow::Result<()> {
    let mut out = None;
    let mut step = Protection::Dred;
    let mut seconds = 20.0;
    let mut seed = 1u64;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || {
            args.next()
                .ok_or_else(|| anyhow::anyhow!("{a} needs a value"))
        };
        match a.as_str() {
            "--out" => out = Some(PathBuf::from(val()?)),
            "--step" => {
                step = match val()?.as_str() {
                    "fec" => Protection::Fec,
                    "dred" => Protection::Dred,
                    other => anyhow::bail!("unknown step {other}"),
                }
            }
            "--seconds" => seconds = val()?.parse()?,
            "--seed" => seed = val()?.parse()?,
            other => anyhow::bail!("unknown argument {other}"),
        }
    }
    let out = out.ok_or_else(|| anyhow::anyhow!("--out DIR is required"))?;
    std::fs::create_dir_all(&out)?;

    let track = tracks::synthetic(seconds, &mut util::Rng::new(seed), 0.5);
    let mut enc = Encoder::new()?;
    enc.set_protection(step)?;
    let mut dec = Decoder::new()?;
    let mut probe = Decoder::new()?;
    let (mut packets, mut pcm) = (Vec::new(), Vec::new());
    let mut sizes = std::collections::BTreeMap::<usize, usize>::new();
    let mut with_dred = 0;
    for (seq, frame) in track
        .mic
        .as_chunks::<OPUS_FRAME_SIZE>()
        .0
        .iter()
        .enumerate()
    {
        let packet = enc.encode(&frame[..])?;
        *sizes.entry(packet.len()).or_default() += 1;
        if probe.dred_parse(&packet, 4 * OPUS_FRAME_SIZE as i32)? > 0 {
            with_dred += 1;
        }
        packets.extend_from_slice(&(seq as u32).to_le_bytes());
        packets.extend_from_slice(&(packet.len() as u16).to_le_bytes());
        packets.extend_from_slice(&packet);
        for s in dec.decode(&packet)? {
            pcm.extend_from_slice(&s.to_le_bytes());
        }
    }
    std::fs::write(out.join("packets.bin"), &packets)?;
    std::fs::write(out.join("pinned.f32"), &pcm)?;
    let n: usize = sizes.values().sum();
    println!(
        "{} ({step:?}): {n} packets, lengths {sizes:?}, {with_dred} carry DRED",
        voipc_audio::libopus::version()
    );
    Ok(())
}
