//! Peer Opus packets through the native decoder.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    l4f_audio::fuzz::fuzz_opus(data);
});
