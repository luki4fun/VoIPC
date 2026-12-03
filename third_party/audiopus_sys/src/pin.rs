// The libopus every VoIPC build carries: xiph's release tarball in opus/,
// checked against this hash by build.rs before anything is unpacked. The hash
// is the one xiph publishes in
// https://downloads.xiph.org/releases/opus/SHA256SUMS.txt. README.md says how
// to move to a new release. build.rs includes this file too, so the pin is
// written once.

/// The libopus release: `opus_get_version_string()` reports `libopus <this>`.
pub const OPUS_VERSION: &str = "1.6.1";

/// SHA-256 of `opus/opus-<OPUS_VERSION>.tar.gz`.
pub const OPUS_SHA256: &str = "6ffcb593207be92584df15b32466ed64bbec99109f007c82205f0194572411a1";
