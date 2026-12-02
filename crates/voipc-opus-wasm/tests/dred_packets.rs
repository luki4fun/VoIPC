//! A 1.15 desktop or Android talker on a lossy path sends DRED (deep redundancy) in the
//! Opus padding of its voice packets (1.15.0, T3.3). The browser's decoder knows nothing
//! of DRED and must play those packets as plain voice. `dred_packets.bin` holds 4 s of
//! them (200 packets of 200 bytes): the bench's synthetic talker through the app's encoder
//! in the burst-protection step, packets 50 to 249 of what
//! `crates/voipc-audio/examples/dred_dump.rs --step dred --seconds 20` writes
//! ([sequence u32 LE][length u16 LE][bytes]...), with the pinned libopus 1.6.1.

use rusty_opus::OpusDecoder;
use voipc_opus_wasm::{decode, Mode, FRAME};

/// The RMS of the same packets as the pinned libopus decodes them (dred_dump's
/// pinned.f32), for the check that the browser hears the same voice.
const PINNED_RMS: f64 = 0.080115;

#[test]
fn packets_carrying_dred_play_as_voice() {
    let raw = include_bytes!("dred_packets.bin");
    let mut decoder = OpusDecoder::new(48_000, 1).expect("decoder");
    let (mut i, mut n, mut padded, mut refused) = (0usize, 0u32, 0u32, 0u32);
    let (mut energy, mut samples) = (0.0f64, 0usize);
    while i + 6 <= raw.len() {
        let len = u16::from_le_bytes([raw[i + 4], raw[i + 5]]) as usize;
        let packet = &raw[i + 6..i + 6 + len];
        i += 6 + len;
        n += 1;
        // Code 3 with the padding bit: where an extension such as DRED rides
        if packet[0] & 3 == 3 && packet[1] & 0x40 != 0 {
            padded += 1;
        }
        let mut out = [0.0f32; FRAME];
        if decode(&mut decoder, packet, Mode::Packet, &mut out) != Some(FRAME) {
            refused += 1;
            continue;
        }
        assert!(out.iter().all(|s| s.is_finite()));
        energy += out.iter().map(|&s| (s as f64).powi(2)).sum::<f64>();
        samples += FRAME;
    }
    assert_eq!(n, 200);
    assert_eq!(refused, 0, "packets the browser's decoder refused");
    assert!(
        padded > 100,
        "{padded} of {n} packets padded: is DRED in them?"
    );
    let rms = (energy / samples as f64).sqrt();
    assert!(
        (rms / PINNED_RMS - 1.0).abs() < 0.01,
        "RMS {rms:.5} where the pinned libopus decodes {PINNED_RMS:.5}"
    );
}

/// The fixture's packets, in order.
fn fixture() -> Vec<&'static [u8]> {
    let raw: &'static [u8] = include_bytes!("dred_packets.bin");
    let mut packets = Vec::new();
    let mut i = 0;
    while i + 6 <= raw.len() {
        let len = u16::from_le_bytes([raw[i + 4], raw[i + 5]]) as usize;
        packets.push(&raw[i + 6..i + 6 + len]);
        i += 6 + len;
    }
    packets
}

fn snr_db(reference: &[f32], got: &[f32]) -> f64 {
    let (mut sig, mut err) = (0.0f64, 0.0f64);
    for (r, g) in reference.iter().zip(got) {
        sig += (*r as f64).powi(2);
        err += (*r as f64 - *g as f64).powi(2);
    }
    10.0 * (sig / err.max(1e-12)).log10()
}

/// A browser listener rebuilds a single lost frame from the in-band FEC of the
/// packet after it, also when that packet carries DRED in its padding (review F4:
/// rusty-opus reads FEC from code-0 packets only, and conceals for these unless
/// the decoder unpads them first). Each lost frame is decoded twice from the same
/// state, from the next packet's FEC and by concealment: FEC must be the closer one
/// to the frame as sent, and never the concealment itself.
#[test]
fn fec_rebuilds_a_lost_frame_from_a_packet_carrying_dred() {
    let packets = fixture();
    let mut full = OpusDecoder::new(48_000, 1).expect("decoder");
    let sent: Vec<[f32; FRAME]> = packets
        .iter()
        .map(|p| {
            let mut out = [0.0f32; FRAME];
            assert_eq!(decode(&mut full, p, Mode::Packet, &mut out), Some(FRAME));
            out
        })
        .collect();
    let (mut fec_db, mut plc_db, mut same, mut n) = (0.0, 0.0, 0, 0);
    for lost in (30..packets.len() - 1).step_by(11) {
        let mut fec = OpusDecoder::new(48_000, 1).expect("decoder");
        let mut plc = OpusDecoder::new(48_000, 1).expect("decoder");
        let mut out = [0.0f32; FRAME];
        for p in &packets[..lost] {
            decode(&mut fec, p, Mode::Packet, &mut out).expect("decodes");
            decode(&mut plc, p, Mode::Packet, &mut out).expect("decodes");
        }
        let next = packets[lost + 1];
        assert!(next[0] & 3 == 3 && next[1] & 0x40 != 0, "a padded packet");
        let (mut by_fec, mut by_plc) = ([0.0f32; FRAME], [0.0f32; FRAME]);
        assert_eq!(decode(&mut fec, next, Mode::Fec, &mut by_fec), Some(FRAME));
        assert_eq!(
            decode(&mut plc, &[], Mode::Conceal, &mut by_plc),
            Some(FRAME)
        );
        same += (by_fec == by_plc) as u32;
        fec_db += snr_db(&sent[lost], &by_fec);
        plc_db += snr_db(&sent[lost], &by_plc);
        n += 1;
    }
    let (fec_db, plc_db) = (fec_db / n as f64, plc_db / n as f64);
    assert_eq!(
        same, 0,
        "of {n} lost frames, FEC was the concealment for {same}"
    );
    assert!(
        fec_db > plc_db + 3.0,
        "FEC {fec_db:.1} dB against concealment {plc_db:.1} dB over {n} lost frames"
    );
}
