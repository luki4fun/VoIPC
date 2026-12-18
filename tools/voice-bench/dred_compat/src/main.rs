//! Decode a packet dump (`dred_dump`: [sequence u32 LE][length u16 LE][bytes]...) with the
//! decoders 1.14 listeners have: the vendored libopus of crates.io audiopus_sys 0.2.2 (a
//! 1.14 desktop or Android app) and rusty-opus as the browser's mixer worklet calls it
//! (`voipc_opus_wasm::decode` with `Mode::Packet`: `decode(packet, FRAME, out)`).
//!
//!   dred-compat DIR
//!
//! Reads DIR/packets.bin, writes DIR/old.f32 and DIR/browser.f32 (f32 LE, one 960-sample
//! frame per packet, silence for a refused one) and prints how many each refused.

use std::ffi::CStr;

use rusty_opus::OpusDecoder;

/// One 20 ms frame at 48 kHz (`voipc_opus_wasm::FRAME`).
const FRAME: usize = 960;

fn main() {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).expect("DIR"));
    let raw = std::fs::read(dir.join("packets.bin")).expect("packets.bin");
    // SAFETY: libopus returns a static NUL-terminated string
    let version = unsafe { CStr::from_ptr(audiopus_sys::opus_get_version_string()) };
    let mut err = 0;
    // SAFETY: 48 kHz mono is a valid configuration; `err` outlives the call
    let old = unsafe { audiopus_sys::opus_decoder_create(48_000, 1, &mut err) };
    assert!(!old.is_null() && err == 0, "opus_decoder_create: {err}");
    let mut browser = OpusDecoder::new(48_000, 1).expect("rusty-opus decoder");
    let (mut old_pcm, mut browser_pcm) = (Vec::new(), Vec::new());
    let (mut n, mut old_refused, mut browser_refused) = (0, 0, 0);
    let mut i = 0;
    while i + 6 <= raw.len() {
        let len = u16::from_le_bytes([raw[i + 4], raw[i + 5]]) as usize;
        let packet = &raw[i + 6..i + 6 + len];
        i += 6 + len;
        n += 1;
        let mut out = [0.0f32; FRAME];
        // SAFETY: a live decoder; `packet` is `len` bytes; `out` holds FRAME samples
        let got = unsafe {
            audiopus_sys::opus_decode_float(
                old,
                packet.as_ptr(),
                len as i32,
                out.as_mut_ptr(),
                FRAME as i32,
                0,
            )
        };
        if got != FRAME as i32 {
            old_refused += 1;
            out = [0.0; FRAME];
        }
        old_pcm.extend(out.iter().flat_map(|s| s.to_le_bytes()));
        let mut out = [0.0f32; FRAME];
        if browser.decode(packet, FRAME, &mut out).ok() != Some(FRAME) {
            browser_refused += 1;
            out = [0.0; FRAME];
        }
        browser_pcm.extend(out.iter().flat_map(|s| s.to_le_bytes()));
    }
    // SAFETY: made above, not used after
    unsafe { audiopus_sys::opus_decoder_destroy(old) };
    std::fs::write(dir.join("old.f32"), old_pcm).expect("old.f32");
    std::fs::write(dir.join("browser.f32"), browser_pcm).expect("browser.f32");
    println!(
        "{n} packets: {} refused {old_refused}; rusty-opus (browser) refused {browser_refused}",
        version.to_string_lossy()
    );
}
