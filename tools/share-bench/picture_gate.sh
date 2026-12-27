#!/usr/bin/env bash
# The CI picture gate (row 6.3), as test.yml's Rust job runs it after `cargo test --workspace`, which has built
# the bench it drives: four small rows of the offline picture bench on the pinned FFmpeg's libx264, scored
# against tools/share-bench/picture_gate.json (picture_gate.py says how). About 2 minutes on a 4-vCPU runner.
#
#   tools/share-bench/picture_gate.sh            (env: BENCH, the bench binary; WORK, a scratch directory)
#
# It makes its own venv from gate-requirements.txt (hashed wheels), and puts the pinned FFmpeg's ffmpeg
# ($FFMPEG_DIR/bin, which has libvmaf) first on PATH. Locally: export FFMPEG_DIR and LD_LIBRARY_PATH as
# `node tools/voipc.mjs ffmpeg linux64` says, build the bench against it, and run under `taskset -c 0-3` (the
# runner's 4 CPUs: libx264 slices by the CPUs it may use) to get what CI gets.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
BENCH="${BENCH:-$ROOT/target/debug/examples/video_bench}"
WORK="${WORK:-${RUNNER_TEMP:-${TMPDIR:-/tmp}}/picture-gate}"
[ -x "$BENCH" ] || { echo "picture gate: no bench at $BENCH (cargo build -p voipc-share --example video_bench)" >&2; exit 1; }
if [ -n "${FFMPEG_DIR:-}" ] && [ -x "$FFMPEG_DIR/bin/ffmpeg" ]; then export PATH="$FFMPEG_DIR/bin:$PATH"; fi
command -v ffmpeg >/dev/null || { echo "picture gate: no ffmpeg on PATH" >&2; exit 1; }
mkdir -p "$WORK"
# A venv whose install failed half way, or that was made from other pins, is made again, not used:
# .installed holds the hash of the requirements it was made from
PINS="$ROOT/tools/share-bench/gate-requirements.txt"
PINNED="$(sha256sum "$PINS" | cut -d' ' -f1)"
if [ "$(cat "$WORK/venv/.installed" 2>/dev/null)" != "$PINNED" ]; then
  python3 -m venv --clear "$WORK/venv"
  "$WORK/venv/bin/pip" install --quiet --disable-pip-version-check --require-hashes --only-binary :all: -r "$PINS"
  echo "$PINNED" > "$WORK/venv/.installed"
fi
echo "picture gate: $(ffmpeg -hide_banner -version | head -1), $(nproc) CPUs, bench $BENCH"
exec "$WORK/venv/bin/python" -I "$ROOT/tools/share-bench/picture_gate.py" check --bench "$BENCH" --work "$WORK" "$@"
