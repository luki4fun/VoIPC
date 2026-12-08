//! The browser's Opus decoder, run inside the mixer's AudioWorklet (H3-05).
//!
//! WebCodecs decodes on arrival: a reordered packet reaches the decoder out of
//! order, and a lost one plays as silence — it has no FEC or PLC to ask for.
//! Here the worklet keeps the packets in its jitter buffer and decodes each at
//! the moment it plays, in order; a lost one is rebuilt from the next packet's
//! in-band FEC, or concealed, exactly as `network.rs` does on the desktop.
//!
//! A raw C ABI rather than wasm-bindgen: an AudioWorklet has no glue to run,
//! and the module stays small. One [`Slot`] per voice: the worklet writes a
//! packet at [`opus_input`], calls [`opus_decode`], and reads the samples at
//! [`opus_output`]. A share's sound gets a stereo slot ([`opus_new_stereo`],
//! row 5.3), whose frames come out as interleaved pairs, left, right.

use rusty_opus::OpusDecoder;

/// One 20 ms frame at 48 kHz, the only frame size VoIPC sends.
pub const FRAME: usize = 960;
/// The largest packet taken: one Opus frame is at most 1275 bytes, and a
/// longer packet is refused as malformed rather than cut.
pub const MAX_PACKET: usize = 1275;

/// One stream's decoder and the buffers the worklet reads and writes.
pub struct Slot {
    decoder: OpusDecoder,
    /// 1, or 2 for a share's sound ([`opus_new_stereo`])
    channels: usize,
    input: [u8; MAX_PACKET],
    /// One frame: [`FRAME`] samples, or [`FRAME`] interleaved pairs on a stereo slot
    output: [f32; 2 * FRAME],
}

/// What [`opus_decode`] does with the packet in the input buffer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Decode it.
    Packet,
    /// It is the packet *after* a lost one: rebuild the lost frame from its
    /// in-band FEC (concealment when it carries none).
    Fec,
    /// Nothing arrived and nothing follows: conceal.
    Conceal,
}

/// Decode into `out` (one frame: [`FRAME`] samples per channel of the
/// decoder, interleaved); the number of samples written per channel, or
/// `None` when the packet is refused. Never more than [`FRAME`].
pub fn decode(
    decoder: &mut OpusDecoder,
    packet: &[u8],
    mode: Mode,
    out: &mut [f32],
) -> Option<usize> {
    if packet.len() > MAX_PACKET {
        return None;
    }
    let n = match mode {
        Mode::Packet if !packet.is_empty() => decoder.decode(packet, FRAME, out),
        Mode::Fec if !packet.is_empty() => {
            // rusty-opus reads in-band FEC from a code-0 packet only
            let mut unpadded = [0u8; MAX_PACKET];
            let packet = as_code_zero(packet, &mut unpadded).unwrap_or(packet);
            decoder.decode_fec(packet, FRAME, out)
        }
        _ => decoder.decode(&[], FRAME, out),
    }
    .ok()?;
    (n <= FRAME).then_some(n)
}

/// A one-frame code-3 packet as the code-0 packet of the same frame, written
/// into `buf`: its padding (where a 1.15 sender's DRED rides, 1.15.0 T3.3)
/// and frame-count byte dropped (RFC 6716 3.2.5). `None` for any other
/// packet, or a malformed one, which is then used as it came.
///
/// rusty-opus' `decode_fec` conceals for every packet that is not code 0, so
/// without this a talker sending DRED would cost a browser listener the
/// in-band FEC of every packet it sends.
fn as_code_zero<'a>(packet: &[u8], buf: &'a mut [u8; MAX_PACKET]) -> Option<&'a [u8]> {
    let &[toc, count, ref rest @ ..] = packet else {
        return None;
    };
    let mut rest: &[u8] = rest;
    // Code 3, one frame (with one frame, a VBR packet codes no lengths)
    if toc & 3 != 3 || count & 0x3f != 1 {
        return None;
    }
    let mut padding = 0usize;
    if count & 0x40 != 0 {
        loop {
            let (&b, tail) = rest.split_first()?;
            rest = tail;
            padding += if b == 255 { 254 } else { b as usize };
            if b != 255 {
                break;
            }
        }
    }
    let frame = &rest[..rest.len().checked_sub(padding)?];
    let out = buf.get_mut(..1 + frame.len())?;
    out[0] = toc & !3;
    out[1..].copy_from_slice(frame);
    Some(out)
}

/// A new voice, or null if the decoder could not be made.
#[no_mangle]
pub extern "C" fn opus_new() -> *mut Slot {
    new_slot(1)
}

/// A new share's sound in stereo (row 5.3): [`opus_decode`] writes [`FRAME`]
/// interleaved pairs, left, right; a mono packet (an older sharer's) plays
/// the same on both. Null if the decoder could not be made.
#[no_mangle]
pub extern "C" fn opus_new_stereo() -> *mut Slot {
    new_slot(2)
}

fn new_slot(channels: usize) -> *mut Slot {
    match OpusDecoder::new(48_000, channels) {
        Ok(decoder) => Box::into_raw(Box::new(Slot {
            decoder,
            channels,
            input: [0; MAX_PACKET],
            output: [0.0; 2 * FRAME],
        })),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Forget a voice.
///
/// # Safety
/// `slot` came from [`opus_new`] and is not used again.
#[no_mangle]
pub unsafe extern "C" fn opus_free(slot: *mut Slot) {
    if !slot.is_null() {
        drop(Box::from_raw(slot));
    }
}

/// Where the worklet writes a packet ([`MAX_PACKET`] bytes).
///
/// # Safety
/// `slot` came from [`opus_new`].
#[no_mangle]
pub unsafe extern "C" fn opus_input(slot: *mut Slot) -> *mut u8 {
    (*slot).input.as_mut_ptr()
}

/// Where the decoded samples are ([`FRAME`] f32s, or [`FRAME`] interleaved
/// pairs on a stereo slot).
///
/// # Safety
/// `slot` came from [`opus_new`].
#[no_mangle]
pub unsafe extern "C" fn opus_output(slot: *mut Slot) -> *const f32 {
    (*slot).output.as_ptr()
}

/// Decode the `len` bytes at [`opus_input`]: `mode` 0 a packet, 1 FEC from
/// the next packet, 2 concealment. The samples written per channel, or -1
/// when the packet is refused (the output is then left as it was).
///
/// # Safety
/// `slot` came from [`opus_new`].
#[no_mangle]
pub unsafe extern "C" fn opus_decode(slot: *mut Slot, len: usize, mode: u32) -> i32 {
    let slot = &mut *slot;
    let mode = match mode {
        0 => Mode::Packet,
        1 => Mode::Fec,
        _ => Mode::Conceal,
    };
    // Refused, not cut: a cut packet is another, malformed one (S-050)
    if len > MAX_PACKET {
        return -1;
    }
    let out = &mut slot.output[..FRAME * slot.channels];
    match decode(&mut slot.decoder, &slot.input[..len], mode, out) {
        Some(n) => n as i32,
        None => -1,
    }
}

/// The fuzz target (fuzz/fuzz_targets/opus_decode.rs), and its replay on
/// stable: arbitrary bytes, cut into packets, through every mode on one
/// decoder, as a hostile peer would feed it; once on a mono decoder (a voice)
/// and once on a stereo one (a share's sound).
#[cfg(any(test, fuzzing))]
pub fn fuzz_decode(data: &[u8]) {
    fuzz_decode_on(data, 1);
    fuzz_decode_on(data, 2);
}

#[cfg(any(test, fuzzing))]
fn fuzz_decode_on(data: &[u8], channels: usize) {
    let mut decoder = OpusDecoder::new(48_000, channels).expect("48 kHz");
    let mut buf = [0.0f32; 2 * FRAME];
    let out = &mut buf[..FRAME * channels];
    let mut rest = data;
    // Each record: a mode byte, a little-endian u16 length, the packet
    while let [mode, lo, hi, tail @ ..] = rest {
        let mode = match mode & 3 {
            0 | 3 => Mode::Packet,
            1 => Mode::Fec,
            _ => Mode::Conceal,
        };
        let len = (u16::from_le_bytes([*lo, *hi]) as usize).min(tail.len());
        let (packet, after) = tail.split_at(len);
        if let Some(n) = decode(&mut decoder, packet, mode, out) {
            assert!(n <= FRAME);
            assert!(
                out[..n * channels].iter().all(|s| s.is_finite()),
                "a decoded sample is not finite"
            );
        }
        rest = after;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusty_opus::{Application, OpusEncoder};

    fn packets(n: usize) -> Vec<Vec<u8>> {
        let mut enc = OpusEncoder::new(48_000, 1, Application::Voip).unwrap();
        (0..n)
            .map(|k| {
                let pcm: Vec<f32> = (0..FRAME)
                    .map(|i| {
                        0.3 * ((k * FRAME + i) as f32 * 2.0 * std::f32::consts::PI * 300.0
                            / 48_000.0)
                            .sin()
                    })
                    .collect();
                let mut out = vec![0u8; MAX_PACKET];
                let len = enc.encode(&pcm, FRAME, &mut out).unwrap();
                out.truncate(len);
                out
            })
            .collect()
    }

    /// A share's stereo sound as the sharers send it (row 5.3): 128 kbps
    /// constant bitrate, a music-like tone, `left` and `right` times it.
    fn stereo_packets(n: usize, left: f32, right: f32) -> Vec<Vec<u8>> {
        let mut enc = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        enc.bitrate_bps = 128_000;
        enc.use_cbr = true;
        (0..n)
            .map(|k| {
                let pcm: Vec<f32> = (0..FRAME)
                    .flat_map(|i| {
                        let t = (k * FRAME + i) as f32 / 48_000.0;
                        let s = 0.2 * (t * 2.0 * std::f32::consts::PI * 440.0).sin()
                            + 0.1 * (t * 2.0 * std::f32::consts::PI * 1_250.0).sin();
                        [s * left, s * right]
                    })
                    .collect();
                let mut out = vec![0u8; MAX_PACKET];
                let len = enc.encode(&pcm, FRAME, &mut out).unwrap();
                out.truncate(len);
                out
            })
            .collect()
    }

    /// Decode `packets` on a fresh slot made by `new`, concealing those in `lost`
    /// (the worklet's FEC try first, from the packet after); each frame's samples.
    fn play(
        new: extern "C" fn() -> *mut Slot,
        packets: &[Vec<u8>],
        lost: &[usize],
    ) -> Vec<Vec<f32>> {
        let slot = new();
        assert!(!slot.is_null());
        let channels = unsafe { (*slot).channels };
        let frames = packets
            .iter()
            .enumerate()
            .map(|(k, p)| unsafe {
                let (bytes, mode) = if lost.contains(&k) {
                    (packets.get(k + 1).map_or(&[][..], |n| &n[..]), 1)
                } else {
                    (&p[..], 0)
                };
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), opus_input(slot), bytes.len());
                assert_eq!(
                    opus_decode(slot, bytes.len(), mode),
                    FRAME as i32,
                    "frame {k}"
                );
                std::slice::from_raw_parts(opus_output(slot), FRAME * channels).to_vec()
            })
            .collect();
        unsafe { opus_free(slot) };
        frames
    }

    fn sides(frames: &[Vec<f32>]) -> (f64, f64) {
        let (mut l, mut r) = (0.0f64, 0.0f64);
        for f in frames {
            for p in f.as_chunks::<2>().0 {
                l += (p[0] as f64).powi(2);
                r += (p[1] as f64).powi(2);
            }
        }
        (l, r)
    }

    /// Row 5.3: a stereo slot keeps a share's two sides apart, plays a mono
    /// packet (an older sharer's) the same on both, and conceals a lost stereo
    /// frame at about its level. skop F4: a mono decoder concealed lost
    /// stereo frames 15-16 dB too quiet (a near-dropout on every loss).
    #[test]
    fn a_stereo_slot_keeps_a_shares_sides_and_conceals_them_at_their_level() {
        let left = play(opus_new_stereo, &stereo_packets(30, 1.0, 0.0), &[]);
        let (l, r) = sides(&left[5..]);
        assert!(
            l > 1.0 && 10.0 * (l / r.max(1e-12)).log10() > 30.0,
            "left only: {l} / {r}"
        );
        let right = play(opus_new_stereo, &stereo_packets(30, 0.0, 1.0), &[]);
        let (l, r) = sides(&right[5..]);
        assert!(
            r > 1.0 && 10.0 * (r / l.max(1e-12)).log10() > 30.0,
            "right only: {l} / {r}"
        );
        // An older sharer's mono packets
        let mono = play(opus_new_stereo, &packets(10), &[]);
        for f in &mono[2..] {
            assert!(f
                .as_chunks::<2>()
                .0
                .iter()
                .all(|p| (p[0] - p[1]).abs() < 1e-4));
        }
        // Lost frames, concealed, against the same frames decoded whole
        let both = stereo_packets(60, 0.8, 0.6);
        let lost = [12usize, 23, 31, 44, 52];
        let whole = play(opus_new_stereo, &both, &[]);
        let concealed = play(opus_new_stereo, &both, &lost);
        let (mut got, mut want) = (0.0f64, 0.0f64);
        for &k in &lost {
            let (gl, gr) = sides(&concealed[k..=k]);
            let (wl, wr) = sides(&whole[k..=k]);
            got += gl + gr;
            want += wl + wr;
        }
        let level = 10.0 * (got / want).log10();
        assert!(
            level > -6.0,
            "concealed frames {level:.1} dB against whole ones"
        );
    }

    #[test]
    fn packets_fec_and_concealment_all_come_out_as_one_frame() {
        let pk = packets(20);
        let slot = opus_new();
        assert!(!slot.is_null());
        let mut energy = 0.0f32;
        for (k, p) in pk.iter().enumerate() {
            let mode = match k {
                7 => 2,  // conceal
                12 => 1, // FEC from the packet after
                _ => 0,
            };
            unsafe {
                std::ptr::copy_nonoverlapping(p.as_ptr(), opus_input(slot), p.len());
                assert_eq!(opus_decode(slot, p.len(), mode), FRAME as i32, "frame {k}");
                let out = std::slice::from_raw_parts(opus_output(slot), FRAME);
                energy += out.iter().map(|s| s * s).sum::<f32>();
            }
        }
        assert!(energy > 1.0, "decoded silence");
        unsafe { opus_free(slot) };
    }

    /// A one-frame code-3 packet, padded or not, reads as the code-0 packet
    /// of its frame; anything else, or a malformed one, is left alone.
    #[test]
    fn a_one_frame_code_3_packet_reads_as_code_0() {
        let mut buf = [0u8; MAX_PACKET];
        // TOC 0x7b (hybrid FB 20 ms, code 3), one frame, padding 3 bytes
        let padded = [0x7b, 0x41, 3, 10, 11, 12, 0xd0, 0xd1, 0xd2];
        assert_eq!(
            as_code_zero(&padded, &mut buf),
            Some(&[0x78, 10, 11, 12][..])
        );
        // A padding length over 254 takes more than one byte
        let mut long = vec![0x7b, 0xc1, 255, 1, 7, 8];
        long.extend([0u8; 255]);
        assert_eq!(as_code_zero(&long, &mut buf), Some(&[0x78, 7, 8][..]));
        // Without padding, VBR or not
        assert_eq!(
            as_code_zero(&[0x7b, 0x01, 5], &mut buf),
            Some(&[0x78, 5][..])
        );
        assert_eq!(
            as_code_zero(&[0x7b, 0x81, 5], &mut buf),
            Some(&[0x78, 5][..])
        );
        // Not this shape: code 0, two frames, too short
        assert_eq!(as_code_zero(&[0x78, 1, 2], &mut buf), None);
        assert_eq!(as_code_zero(&[0x7b, 0x02, 1, 2], &mut buf), None);
        assert_eq!(as_code_zero(&[0x7b], &mut buf), None);
        // Malformed: more padding than bytes, a length byte missing
        assert_eq!(as_code_zero(&[0x7b, 0x41, 9, 1, 2], &mut buf), None);
        assert_eq!(as_code_zero(&[0x7b, 0x41], &mut buf), None);
        assert_eq!(as_code_zero(&[0x7b, 0x41, 255], &mut buf), None);
    }

    #[test]
    fn a_garbage_packet_is_refused_not_a_panic() {
        let slot = opus_new();
        unsafe {
            for b in [0x00u8, 0xff, 0x7c, 0x03] {
                std::ptr::write_bytes(opus_input(slot), b, MAX_PACKET);
                let n = opus_decode(slot, MAX_PACKET, 0);
                assert!(n == -1 || (0..=FRAME as i32).contains(&n));
            }
            // An oversized length is refused, never cut into another packet
            // or read past the buffer (S-050)
            assert_eq!(opus_decode(slot, usize::MAX, 0), -1);
            assert_eq!(opus_decode(slot, MAX_PACKET + 1, 0), -1);
            opus_free(slot);
        }
    }

    #[test]
    fn the_fuzz_target_runs_on_stable() {
        fuzz_decode(&[0, 1, 2, 3, 255, 0xfc, 0x80, 0x41]);
        let records: Vec<u8> = packets(3)
            .iter()
            .enumerate()
            .flat_map(|(i, p)| {
                let len = (p.len() as u16).to_le_bytes();
                [vec![i as u8, len[0], len[1]], p.clone()].concat()
            })
            .collect();
        fuzz_decode(&records);
        // and every input the nightly fuzz run kept (fuzz/README.md)
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fuzz/regressions/opus_decode");
        for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            fuzz_decode(&std::fs::read(file.path()).unwrap());
        }
    }
}
