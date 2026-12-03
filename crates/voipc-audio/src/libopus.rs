//! Which libopus this build runs (1.15.0, T3.1).
//!
//! Every native build links one libopus: xiph's 1.6.1, built from the release
//! tarball pinned by SHA-256 in third_party/audiopus_sys and linked
//! statically, with DRED and deep PLC built in. Before 1.15 the crates.io
//! audiopus_sys picked the system's libopus wherever pkg-config found one and
//! its own 2019-2020 snapshot elsewhere, so a developer's build and the
//! releases ran different codecs and nothing said so. The tests below fail
//! when that happens again; the app logs the version at start.

use std::ffi::CStr;

use audiopus::ffi;

/// What the linked libopus calls itself, e.g. `libopus 1.6.1`.
pub fn version() -> &'static str {
    // SAFETY: libopus returns a pointer to a static, NUL-terminated string.
    unsafe { CStr::from_ptr(ffi::opus_get_version_string()) }
        .to_str()
        .unwrap_or("libopus (version not readable)")
}

/// The version string of the pinned release.
pub fn pinned() -> String {
    format!("libopus {}", ffi::OPUS_VERSION)
}

/// Whether this binary runs the pinned libopus.
pub fn is_pinned() -> bool {
    version() == pinned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decoder::Decoder;
    use audiopus::coder::Encoder;
    use audiopus::{Application, Channels, SampleRate};

    #[test]
    fn links_the_pinned_libopus() {
        assert_eq!(
            version(),
            pinned(),
            "this build links another libopus than third_party/audiopus_sys pins"
        );
    }

    /// T3.3 sends DRED; a libopus built without it answers OPUS_UNIMPLEMENTED.
    #[test]
    fn dred_is_built_in() {
        let mut enc = Encoder::new(SampleRate::Hz48000, Channels::Mono, Application::Voip).unwrap();
        enc.set_encoder_ctl_request(ffi::OPUS_SET_DRED_DURATION_REQUEST, 100)
            .expect("libopus without DRED");
        assert_eq!(
            enc.encoder_ctl_request(ffi::OPUS_GET_DRED_DURATION_REQUEST)
                .unwrap(),
            100
        );
    }

    /// Deep PLC conceals a loss differently from the classic PLC, so the
    /// same loss decoded at complexity 0 and 5 differs only when it is built
    /// in. Speech-like input (a 140 Hz voice with harmonics, at the app's
    /// encoder settings) so that the concealment has something to go on.
    #[test]
    fn deep_plc_is_built_in() {
        let mut enc = crate::encoder::Encoder::new().unwrap();
        let mut classic = Decoder::with_complexity(0).unwrap();
        let mut deep = Decoder::with_complexity(5).unwrap();
        let mut t = 0usize;
        for _ in 0..25 {
            let pcm: Vec<f32> = (0..voipc_protocol::voice::OPUS_FRAME_SIZE)
                .map(|_| {
                    t += 1;
                    let x = t as f32 / 48_000.0 * 140.0 * std::f32::consts::TAU;
                    0.2 * (x.sin() + 0.5 * (2.0 * x).sin() + 0.25 * (3.0 * x).sin())
                })
                .collect();
            let packet = enc.encode(&pcm).unwrap();
            assert_eq!(
                classic.decode(&packet).unwrap(),
                deep.decode(&packet).unwrap()
            );
        }
        let mut differ = false;
        for _ in 0..3 {
            differ |= classic.decode_lost().unwrap() != deep.decode_lost().unwrap();
        }
        assert!(
            differ,
            "complexity 5 conceals like 0: libopus without deep PLC"
        );
    }
}
