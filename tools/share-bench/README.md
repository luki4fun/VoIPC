# Share bench

Measures what a viewer of a screen share sees and hears. Dev only: nothing here ships, and the self-test
half (`client/src/web/selftest-share-bench.ts`, `selftest-share-rec.js`) is only in a `VOIPC_SELFTEST=1` bundle.

- **Offline picture (B1):** the real encode path (convert, encode, the wire's frame cap, decode, the viewer's
  render) on a virtual clock, scored with VMAF, PSNR and SSIM per plane, OCR, colour error, geometry, rate and timing.
  `run_picture.sh` / `picture_matrix.py` drive the bench binary, `score_picture.py` scores, `tamper.py` is the
  controls' wire tamperer.
- **Live lanes (B2):** the real browser client over a real relay with real E2E, a headless Chromium sharer and
  viewer in a private network namespace with netem profiles: latency, freezes, cadence, recovery, A/V offset, the
  share sound (stereo, clicks, dropouts) and voice loss while sharing. `lane_browser.sh` runs one row,
  `matrix.sh` a set, `score_timing.py`, `score_sound.py`, `score_live_picture.py` and `report.py` score.
- **Controls and spread (B3):** `controls.py` runs the negative controls (every one must be caught), `spread.py`
  the run-to-run spread the floors come from.

Every scene is drawn from its frame number alone and carries that number in a barcode, so each received frame maps
back to the exact picture it was made from (`scenes.py`).

## Where things live

Everything the bench makes stays under `$SHARE_Q_DIR`, default `<repo>/target/share-q/`, never committed:
`venv/`, `assets/` (scenes and the film), `out/<B1|B2|B3>-<name>/` (results), `look/` (side-by-side clips),
`tmp/`. Every heavy step takes `<repo>/target/heavy.lock` itself and waits for 8 GiB of MemAvailable.

## Set up (once)

```sh
SQ=target/share-q
python3 -m venv $SQ/venv && $SQ/venv/bin/pip install -r tools/share-bench/requirements.txt
$SQ/venv/bin/python -I tools/share-bench/scenes.py build $SQ/assets/scenes     # every scene, 20 s each
```
Also on `PATH`: `ffmpeg` with libvmaf (9.1 here), `tesseract` 5 with the eng data, Chromium, node 22, and for the
lanes `openssl`, `unshare`, `tc`, `iptables`. The scenes use the DejaVu fonts (`scenes.py` names the files). The film
rows want `$SQ/assets/film/bbb-150s-20s.mp4` (Big Buck Bunny 1080p60 with stereo, CC BY 3.0 Blender Foundation;
20 s from 150 s); every other row runs without it.

## How to run

### Offline picture (B1)
```sh
tools/share-bench/run_picture.sh quick <name>      # quick matrix, 96 rows (~16.5 min at 6 rows at a time)
tools/share-bench/run_picture.sh full <name>       # full matrix, ~480 rows (~1.5 h)
tools/share-bench/run_picture.sh look <name>       # 6 side-by-side clips -> target/share-q/look/
tools/share-bench/run_picture.sh rows <name> --only code-scroll-1920x1080-30.p1080-30.L0.libx264
target/share-q/venv/bin/python -I tools/share-bench/paired_picture.py target/share-q/out/B1-<a> target/share-q/out/B1-<b>
target/share-q/venv/bin/python -I tools/share-bench/picture_matrix.py retable <name>   # re-read rows after a scorer change
```
`run_picture.sh` builds the bench binary, `crates/voipc-share/examples/video_bench` (`NO_BUILD=1` skips it): the
app's own frame path (`voipc-share`) on a virtual clock, with the l4f-video this repository pins.
Extra flags go to `picture_matrix.py`:
`--jobs N` (rows at a time, default 6), `--threads N` (ffmpeg and libvmaf threads per row, default 4), `--frames N`
(smoke: N source frames per row), `--only SUBSTR ...`. **Never run two NVENC processes at once** (the driver crashes
with several): use `--jobs 1` for NVENC rows, and for timing questions.

Row id: `<scene>-<W>x<H>-<srcfps>.p<preset>-<fps>.<L0..L3|walk>.<encoder>`. A 1080p30 row takes about 60 s, a 720p30
row 35 s, a 1080p60 row 145 s (6 rows at a time). Results: `target/share-q/out/B1-<name>/table.md` (one line per row),
`table.csv`, `rows.jsonl`, and per row `<row>/`: `bench.json` (rates, sizes, timing, `hash` of every wire frame),
`frames.csv` (per encode), `timeline.csv` (per source instant: which encode is shown),
`{decoded,native}.perframe.csv` (VMAF, PSNR Y/Cb/Cr, SSIM Y/U/V per frame), the libvmaf JSON and SSIM logs,
`stills.json` (OCR, ΔE00, circle), two PNGs.

A source whose shape is not the preset box's (1920x1200, 2560x1080) goes out in its own shape (1.16, voipc-share
`size.rs`); the bench's viewer letterboxes it into the box as a viewer's CSS does (`viewer::fit_into`), and the row
is scored against the `ideal` reference (read `VMAF ideal`, not `VMAF app`) with its stills as `--shape fit`.

The bench binary alone: `target/release/examples/video_bench --src scene.mkv --src-size 1920x1080 --src-fps 30 --preset 720 --fps 30
--encoder libx264 --level 0 --summary out.json` (the header of its `main.rs` lists every flag). The scorer alone:
`score_picture.py stream|frames --help`.

### Live lanes (B2)
```sh
export TMPDIR=$PWD/target/share-q/tmp
flock target/heavy.lock env VOIPC_SELFTEST=1 npm run web   # web bundle + relay, once per client change (~3 min warm)
tools/share-bench/matrix.sh quick <name>      # 16 rows, ~16 min of lanes -> target/share-q/out/B2-quick-<name>/report.md
tools/share-bench/matrix.sh full <name>       # 92 rows, ~95 min
# one row by hand (takes the heavy lock itself):
SECS=25 SOUND=flash-beep tools/share-bench/lane_browser.sh clean flash-beep-1920x1080-30 target/share-q/out/B2-x/clean-av
```
- `lane_browser.sh <profile> <scene> <run-dir>`; env `SOUND` (none|flash-beep|stereo-test|film), `RES`
  (480|720|1080, default 1080), `SECS` (watch length, default 25), `PROBE=0`, `PIC_EVERY=N`, `TALK=0`, `HOLE_AT`
  (burst, default 12 s). Its header lists the profiles and everything else. A 25 s row takes 47-75 s.
- `jitnr` is `jitter` without its reordering: `delay 40ms 25ms rate 1gbit` (with a rate netem sends each packet no
  earlier than the one before it; 2000 UDP packets 1 ms apart: `jitter` swapped 964 pairs, `jitnr` 0).
- `bneck` is a byte-limited bottleneck: `delay 20ms`, then `tbf rate 6mbit burst 15000 limit 75000` (a 75,000-byte
  queue, 100 ms at 6 Mbit/s), with lo's MTU at 1500. `capped`'s netem `limit 100` counts skbs, and a GSO batch is one
  skb, so its queue holds about twice the bytes of a 100-packet router buffer; tbf counts bytes. Both hops cross the
  one class, as in `capped`.
- `twolossy` is `two` with a third viewer, bob3, on a lossy5 link of his own (127.0.0.4, through bob2's netem
  class): a clean viewer and two lossy ones, so it shows what two bad links cost the share (its keyframes, the
  clean viewer's level). `score_timing.py` scores bob3 as it scores bob2.
- `prep_assets.sh <scene> [sound]` makes `target/share-q/out/B2-assets/<scene>.webm` once (lossless VP9 4:4:4).
- Scene `none` is a camera and voice without a share, scored by `score_camera.py` (refusals, steps, pauses, frames,
  voice lateness); profiles `wifi-jitter` (a healthy link with Wi-Fi's delays) and `thin` (a viewer too small for a
  camera) are for it.
- `matrix.sh` takes the lock per row; `ROWS="clean-code capped-av"` runs only those rows.
- Scorers alone: `target/share-q/venv/bin/python -I tools/share-bench/score_timing.py RUN`, `score_sound.py RUN`,
  `score_live_picture.py RUN`, `report.py MATRIX_DIR`.

### Controls and spread (B3)
```sh
PY="target/share-q/venv/bin/python -I"
$PY tools/share-bench/controls.py picture [--base B1-B3base] [--only NAME ...]   # 15 rows, ~5 min
$PY tools/share-bench/controls.py live [--base B2-quick-B3base] [--only NAME ...] # 6 lanes, ~6 min
$PY tools/share-bench/controls.py offline [--base B2-quick-B3base]                # seconds, no lock
$PY tools/share-bench/controls.py report       # -> target/share-q/out/B3-controls/controls.md
$PY tools/share-bench/controls.py all          # all four in order
$PY tools/share-bench/spread.py picture <run> <run> <run>
$PY tools/share-bench/spread.py live <run> <run> <run>
```
`--base` names the run (a folder under `target/share-q/out/`) the controls are compared with. The floors live in
`controls.py` `FLOORS`, copied from the table below.

### The CI picture gate
CI's Rust job ends with `picture_gate.sh` (row 6.3): four small rows (scenes drawn at 1280x720 or 1280x800 for 6 s,
`scenes.py --size`) through the debug `video_bench` its `cargo test` built, on the pinned FFmpeg's libx264, scored by
`score_picture.py stream` on both views and judged by `picture_gate.py` against `picture_gate.json`: a row fails past
the worst of its baseline runs by max(3 x their spread, 1.5 VMAF / 3 VMAF at p5 / 0.5 dB PSNR / 0.005 SSIM), on 15 %
more bits, or on more keyframes. The baseline is measured as CI runs it: the bench built against the pinned FFmpeg
and 4 CPUs (libx264 slices by the CPUs it may use).
```sh
export FFMPEG_DIR=~/.local/share/voipc/ffmpeg-linux64 LD_LIBRARY_PATH=~/.local/share/voipc/ffmpeg-linux64/lib
export CARGO_TARGET_DIR=target/share-q/gate-target PATH=$FFMPEG_DIR/bin:$PATH
cargo build --locked -p voipc-share --example video_bench
BENCH=$CARGO_TARGET_DIR/debug/examples/video_bench
taskset -c 0-3 $SQ/venv/bin/python -I tools/share-bench/picture_gate.py check --bench $BENCH   # the gate
taskset -c 0-3 $SQ/venv/bin/python -I tools/share-bench/picture_gate.py measure 5 --bench $BENCH --out runs.jsonl
$SQ/venv/bin/python -I tools/share-bench/picture_gate.py baseline runs.jsonl   # rewrites picture_gate.json
```
A change that moves the picture on purpose re-measures the baseline in the same change, and says why.
`--bench-arg` passes a flag to the bench (`--bench-arg=--rate-scale --bench-arg=0.6`: a control that must go red).
Without libvmaf the gate judges PSNR (ffmpeg's psnr filter, `score_picture.py --no-vmaf`) and SSIM only.

## Floors
**A change is real only when it beats the spread on every run.** Run the row before and after at least as many
times as the table's spread came from (B1: 3 runs for libx264, 1 is enough for NVENC and VAAPI, which encode
bit-exactly; B2: 3 runs), and call it real only when every after-run lies beyond every before-run by more than the
floor. Below the floor, a difference means nothing, whatever its sign. Compare paced live runs only with paced runs.
Read A/V changes on `av_added`, and a 60 fps row's drawn fps against `sharer.fps_source`.

| bench | metric | floor | from |
|---|---|---|---|
| B1 | VMAF mean (decoded, native, fresh) | 0.75 | libx264 0.71 (still), 0.40 on moving scenes; NVENC/VAAPI 0 |
| B1 | VMAF p5 / min | 4.5 | libx264 still 720p30 L3 4.04 (other scenes far less) |
| B1 | PSNR Y / Cb / Cr | 0.2 dB | libx264 0.13 / 0.165 / 0.147 (still) |
| B1 | SSIM Y / U / V | 0.001 | libx264 0.0004 |
| B1 | CER at rest vs truth / vs reference | 0.008 / 0.025 | libx264 0.0075 / 0.023 (colour-chart 720p L3) |
| B1 | CER while moving (code-scroll) | 0.001 | libx264 0.0003 over 3 runs of one row; NVENC 0 |
| B1 | CER of one colour-text label | 0.01 NVENC/VAAPI, 0.03 libx264 | one character of 25 on one of 4 frames |
| B1 | dE00 mean | 0.05 | spread 0; ffmpeg's conversion rounds |
| B1 | circle aspect | 0.005 | spread 0; the reference reads 1.004 |
| B1 | kbps actual | 50 | libx264 46.1 (slides 1080p30 L0) |
| B1 | key KB max | 3.5 | libx264 3.2 |
| B1 | frames over the cap, held instants | 1 | the bench is deterministic |
| B1 | encode / convert / JPEG ms p50 | 5 | libx264 4.8, VAAPI 3.0 (6 rows at a time); `--jobs 1` for timing questions |
| B2 | latency p50 | 2 ms clean, 22 ms capped | three runs |
| B2 | latency p95 | 2 ms clean, 15 ms capped | |
| B2 | ttff | 40 ms clean, 85 ms capped | |
| B2 | fps drawn | 0.25 (30 fps) / 1.0 (60 fps) clean, 1.1 capped | |
| B2 | freezes > 200 ms | clean: 0, so one freeze is real; capped: 2 | |
| B2 | longest freeze | 170 ms (capped) | |
| B2 | viewer content jitter, step sd / p5..p95 | 1 / 1.5 ms clean, 2 / 14 ms capped | |
| B2 | source content jitter step sd | 3 ms | 1.5-4.1 on clean-code |
| B2 | audio latency | 15 ms | 53.3-68.5 over clean-stereo and the sound controls that do not touch it |
| B2 | share sound delay (`share_sound_delay_ms`, the pages' own stamps) | none measured yet: read it with audio latency | the envelope match found 0-3 chunks on lossy5-stereo, so P4b reads the delay from the sharer's share clock and the viewer's heard stamps instead |
| B2 | A/V: av_added | 25 ms | 28.4 / 35.5 (baseline, av120) and per-flash range 35-53 in one run |
| B2 | A/V: av_view, av_src | 25 ms, and read them with av_added | the page starts the sound with a 15-20 ms jitter |
| B2 | dropouts, clicks | one event | 0 on every clean row |

NVENC and VAAPI encode the same bytes run to run, so each of their picture metrics is exactly reproducible (equal
`hash` in `bench.json`); libx264 does not (11 sliced threads in CBR), which is why its rows need three runs a side.
