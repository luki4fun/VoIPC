# l4f-audio

A voice engine: capture, Opus encode and decode (with DRED), jitter buffer, playout, mixing,
spatial audio, noise suppression and echo cancellation. The format is fixed, in `format`: 48 kHz
mono Opus in 20 ms frames at a constant bitrate. Desktop audio goes through cpal, Android through
Oboe.

## Use

It needs libopus 1.6.1 with DRED, which the crates.io `audiopus_sys` does not build. Patch it at
the root of the workspace that uses this crate:

```toml
[dependencies]
l4f-audio = { git = "https://github.com/luki4fun/l4f-audio.git", tag = "v0.1.0" }

[patch.crates-io]
audiopus_sys = { git = "https://github.com/luki4fun/l4f-audiopus-sys.git", tag = "v0.1.0" }
```

`libopus::version()` reports what got linked. The crate's own tests fail on another libopus.

On Linux, the build needs CMake and the ALSA headers (`libasound2-dev`).

`fuzz_jitter` and `fuzz_opus` (behind `cfg(any(test, fuzzing))`) are the fuzz entry points. The
inputs that once crashed them live in `fuzz/regressions/`, and `cargo test` replays them.

## Licence

MIT, see `LICENSE`.
