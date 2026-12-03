//! FFI bindings to libopus, standing in for the crates.io `audiopus_sys`
//! through `[patch.crates-io]` in the workspace's Cargo.toml (and fuzz/'s).
//!
//! The bindings are audiopus_sys 0.2.2's, unchanged (`src/bindings.rs`). What
//! differs is the library behind them: build.rs always builds the pinned
//! libopus from xiph's release tarball and links it statically. It never asks
//! pkg-config or an `OPUS_*` variable, so a developer's build, CI, the voice
//! bench and every release link the same codec (VoIPC 1.15.0, FA-3 F1).
//! Every function and constant the 0.2.2 bindings declare is unchanged in the
//! 1.6.1 headers; README.md has the check.

mod bindings;
pub use bindings::*;

mod pin;
pub use pin::{OPUS_SHA256, OPUS_VERSION};

/// Encoder requests libopus 1.5 added for DRED, which the 0.2.2 bindings
/// predate (values from 1.6.1's `include/opus_defines.h`). A library built
/// without DRED answers them with `OPUS_UNIMPLEMENTED`.
pub const OPUS_SET_DRED_DURATION_REQUEST: i32 = 4050;
pub const OPUS_GET_DRED_DURATION_REQUEST: i32 = 4051;
