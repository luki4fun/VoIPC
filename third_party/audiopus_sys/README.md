# audiopus_sys, pinned to libopus 1.6.1

The libopus every VoIPC native build links: Linux, Windows (the cross build and a native one), Android (all ABIs),
the tests, the fuzz targets and the voice bench. It replaces the crates.io `audiopus_sys` through
`[patch.crates-io]` in the workspace's `Cargo.toml` and in `fuzz/Cargo.toml`.

- `src/bindings.rs`: the bindings of audiopus_sys 0.2.2, byte for byte (ISC, `LICENSE.md`).
- `opus/opus-1.6.1.tar.gz`: xiph's release tarball, unchanged. `opus/COPYING` is its licence (BSD-3-Clause), kept
  beside it for the third-party notices.
- `src/pin.rs`: the version and the tarball's SHA-256. `build.rs` refuses to build from a tarball with another hash.
- `build.rs`: unpacks the tarball into `OUT_DIR` and builds it with CMake, statically, as a Release build in every
  cargo profile. It never asks pkg-config and reads no `OPUS_*` variable.

## Why (1.15.0, FA-3 F1)
The crates.io audiopus_sys linked the system's libopus wherever pkg-config found one, and otherwise built its own
copy from 2019-2020 (between 1.3.1 and 1.4). So developer builds on Linux ran libopus 1.6, while the releases
(Linux, Windows, Android) shipped the old copy. Every voice-quality number measured on a developer machine was
measured on a codec no user had. It also kept a cached target directory on whatever it had linked first, because
its build script declares no `rerun-if-env-changed`.

## Build options
- `OPUS_DRED=ON`: Deep REDundancy (track T3.3 sends it). It also builds deep PLC in.
- Deep PLC runs only when a decoder asks for complexity 5 or more (`src/opus_decoder.c`: `enable_deep_plc =
  complexity >= 5`). `crates/voipc-audio/src/decoder.rs` sets it (`DECODER_COMPLEXITY`).
- `OPUS_OSCE=OFF`: LACE, NoLACE and the bandwidth extension. They add about 16 MB of weights, and they only act from
  decoder complexity 6. FA-3 measured them taking 0.03 PESQ off clean speech.
- Everything else is libopus' default: float, intrinsics with runtime CPU detection, hardening, fortify-source and
  stack protector where the compiler has them.
- Android: the NDK's CMake toolchain for the target's ABI at API 26, unless a `CMAKE_TOOLCHAIN_FILE` is named for the
  target (`tools/tasks/android.mjs` names `ndk-arm64-toolchain.cmake` for aarch64). It needs `ANDROID_NDK_HOME`.
- 32-bit ARM (armv7 Android): `OPUS_PRESUME_NEON=ON`. 1.6.1 fails to link there with NEON detected only at runtime:
  `dnn/arm/dnn_arm.h` then calls `DNN_COMPUTE_LINEAR_IMPL`, which `dnn/arm/arm_dnn_map.c` defines only for
  dot-product CPUs. Presuming NEON is what aarch64 builds by default; the NDK compiles armeabi-v7a with NEON anyway.
- The CMake build directory is configured from scratch on every run of build.rs, so a changed toolchain file cannot
  leave options from an earlier configuration in CMake's cache.
- Windows cross build: `xwin-msvc-toolchain.cmake` (named in `.cargo/config.toml`) chains to cargo-xwin's toolchain.

## Checks
- `crates/voipc-audio/src/libopus.rs` has the tests: the linked library reports `libopus 1.6.1`, DRED answers its
  request, and deep PLC conceals differently from the classic PLC. They run with `cargo test --workspace`.
- The app logs `Opus codec: libopus 1.6.1` at start, or an error naming both versions when they differ.
- ABI: every function and constant in `src/bindings.rs` is unchanged in 1.6.1's headers. 1.4-1.6 only added to
  `opus.h`, `opus_defines.h` and `opus_multistream.h` (the 24-bit and DRED calls, new requests). All 73 numeric
  constants were compared and are equal (T3.1, 2026-12-02).

## Moving to a new libopus release
1. Take the newest release on https://downloads.xiph.org/releases/opus/ that is at least 7 days old.
2. Download it over https and compare its SHA-256 with xiph's `SHA256SUMS.txt` in the same directory.
3. Replace the tarball in `opus/` and `opus/COPYING` (from the tarball). Update `src/pin.rs`, the version's build
   metadata in `Cargo.toml`, and the `audiopus_sys` entries of `Cargo.lock` and `fuzz/Cargo.lock`.
4. Diff the headers in `include/` against the previous release for anything the bindings use.
5. Run the voipc-audio tests, and the voice bench paired against the previous release
   (`~/.claude/plans/voice-q/bench-B3.md`, "How later steps should use this").
