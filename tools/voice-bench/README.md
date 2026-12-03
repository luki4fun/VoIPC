# Voice bench

Measures what a listener hears. Dev only. Its CI gate (1.15) lives with the code it measures, in
[l4f-audio](https://github.com/luki4fun/l4f-audio): `bench/ci-gate.sh` runs ten synthetic rows (no downloaded
assets, no Python) and `bench/gate.mjs` checks the bench's own deterministic counters against
`bench/gate-limits.json` (glitches, underrun holes, concealment, jitter depth, the one packet size; where each
limit came from is written in that file). `SEED_OFFSET=100|200` runs the other seed sets. It reads no waveform: a
removed fade passes it (score.py's clicks catch that).

The native scripts here (`run.sh`, `echo-matrix.sh`, `ptt_press.sh`, `dred_compat.sh`) build the bench in a clone
of l4f-audio: `L4F_AUDIO`, by default `../l4f-fix/l4f-audio` beside this repository. They measure what that clone
holds, so check it out at the tag this repository pins (`Cargo.toml`) to measure what the app ships.

- **Native bench** (l4f-audio's `examples/voice_bench/`): sender → seeded network → receiver → simulated
  playback device, in virtual time (60 s of call in about 1 s, bit-for-bit repeatable per seed). It drives the
  product code the app runs: `voice_send::CaptureChain` / `FrameAssembler`, `capture::push_input`,
  `voice_mix::Lane` / `Playout` / `wake`, `playback::fill_output` / `playback_ring`, the jitter buffer on an
  injected clock. What it still models of the app's loops is listed at the top of `sender.rs` and `receiver.rs`.
- **Browser lane** (`live-browser.sh`): the real browser client over a real relay with real E2E, two headless
  Chromium processes in a private network namespace.

Everything it writes lives under `$VOICE_BENCH_DIR`, default `<repo>/target/voice-bench/`: `venv/`, `assets/`,
`out/`, `tmp/`, `build/` (its own cargo target dir).

## Set up (once)

```sh
tools/voice-bench/setup.sh
```

Makes the venv from `requirements.txt` (pinned) and fetches the assets in `assets.sha256` (VoiceBank-DEMAND test
sets p232/p257 at 48 kHz, about 400 MB, and the DNSMOS models, CC BY 4.0), each checked against its SHA-256.
What is already there is checked, not fetched. It refuses to run when `$CI` is set.

## Run

```sh
tools/voice-bench/run.sh quick NAME          # 29 runs, ~2.5 min
tools/voice-bench/run.sh full NAME           # ~190 runs incl. 10-minute drift talkers
tools/voice-bench/run.sh synthetic NAME      # no downloaded assets, ~1 min
SEED_OFFSET=100 tools/voice-bench/run.sh quick NAME-s100
```

- `run.sh` takes `target/heavy.lock` itself (do not wrap it in `flock`), waits for 8 GiB of free memory, builds
  the bench and writes `out/<mode>-<NAME>/`: per run `counters.json`, `timeline.json`, `scores.json`,
  `manifest.json`; per matrix `report.md` and `manifest.json`.
- **The libopus it links** is the one every build links since 1.15.0: libopus 1.6.1, pinned and built by
  `l4f-audiopus-sys` (a `[patch.crates-io]` in l4f-audio's `.cargo/config.toml`), in the bench's own target dir
  `target/voice-bench/build`. The marked block at the top of `run.sh` says so. Every manifest records the linked
  library's version string; the matrix manifest adds the `audiopus_sys` version (`0.2.2+opus.1.6.1`).
- `paired.py BASE_PREFIX NEW_PREFIX` prints the paired table of two matrices made on the three seed sets, with a
  verdict only where all three move the same way beyond the floors below.
- Switches: `KEEP_WAVS=1` keeps the WAVs (each run is deterministic, so re-running one to listen takes seconds);
  `HASH_WAVS=1` keeps their SHA-256 in `wavs.sha256` (to prove a refactor byte-equal); `NO_BUILD=1` reuses the
  binary already built; `JOBS` (default 6); `NO_DNSMOS=1`.
- One run by hand: `target/voice-bench/build/release/examples/voice_bench --out DIR [options]` (the options are
  in the header of `main.rs`), then `target/voice-bench/venv/bin/python -I tools/voice-bench/score.py DIR`.
- `controls.py`: the negative controls (each metric must catch a known injected defect). `spread.py`: the spread
  over seed sets, and `--same A B` lists every metric that differs between two matrices of the same seeds.
- Browser lane: build a self-test bundle and the relay once (`VOIPC_SELFTEST=1 npm run web`, under the heavy
  lock), then `tools/voice-bench/live-browser.sh clean|jitter|lossy5|burst` and
  `live-browser-score.py RUN_DIR`. The lane's hooks (`client/src/web/selftest-bench.ts`, the mixer worklet's
  `bench-tap`) exist only in a `VOIPC_SELFTEST` build, and the worklet obeys `bench-tap` only on a node that
  bench mode built.

## How to compare

- **Paired, on three seed sets:** the same scenarios with `SEED_OFFSET=0`, `100` and `200`, before and after.
  A change is real only if all three seed sets move the same way.
- **Resolution floors** under which a paired difference means nothing, whatever its sign:
  - ESTOI 1e-4 was the old floor, and it is too tight: ESTOI is not bit-reproducible (pystoi's threaded
    numerics). Scoring the same WAVs twice spread it by up to 2e-4, and matrices with byte-identical WAVs
    differed by up to 5.3e-4 (2026-12-02, 87 pairs). Read ESTOI differences under 1e-3 as noise;
  - latency 1 ms;
  - onset 5 ms;
  - one click or one dropout event.
- A refactor that must not change behaviour is proven with `HASH_WAVS=1`: every WAV hash, `counters.json` and
  `timeline.json` equal.

## Measurement traps

1. **Bench the library that ships.** The bench links the pinned libopus every build ships (above). A change touching
   FEC, bitrate, CBR or DTX measured on another library says nothing about what ships.
2. **Paired runs, seed sets 0/100/200** (above).
3. **PESQ under the high-pass filter is compressed.** The WebRTC high-pass phase costs about 0.4-0.8 PESQ-WB on
   every desktop row (Chromium's APM the same in the browser). Never compare PESQ deltas across chains with and
   without it.
4. **Echo rows reward a dead canceller.** PESQ, STOI, dropouts and double-talk all rise when the AEC does less.
   Read ERLE and echo-at-listener first.
5. **The drift profiles run at 200 ppm**, 4-10x a real clock pair. Scale event rates, not end states.
6. **The bench has no CPU time and no scheduling.** Any lowered cushion needs a real Windows and Android check
   before it ships (the 0.10.0 crack class).
