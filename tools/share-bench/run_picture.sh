#!/usr/bin/env bash
# Share bench, offline picture runs (B1): build voipc-share's video_bench example and run a matrix, all under the
# machine's heavy lock, with temp files on disk (not /tmp, which is RAM).
#
#   tools/share-bench/run_picture.sh quick NAME            the quick matrix (96 rows), ~15 min
#   tools/share-bench/run_picture.sh full NAME             the full matrix (~480 rows), ~1.5 h
#   tools/share-bench/run_picture.sh look NAME             6 side-by-side clips into target/share-q/look/
#   tools/share-bench/run_picture.sh rows NAME --only code-scroll-1920x1080-30.p1080-30.L0.libx264
#
# Extra arguments go to picture_matrix.py (--jobs N, --threads N, --frames N, --only SUBSTR ...).
# Results: target/share-q/out/B1-NAME/{table.md,table.csv,rows.jsonl,<row>/}. Compare two runs with
# paired_picture.py. Env: NO_BUILD=1 (run the binary already built).
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SQ=${SHARE_Q_DIR:-$ROOT/target/share-q}
LOCK=$ROOT/target/heavy.lock
export TMPDIR=$SQ/tmp
mkdir -p "$TMPDIR"
[ $# -ge 2 ] || { sed -n '2,12p' "$0"; exit 2; }

# Wait while memory is short (each row holds a few 1080p frames, libvmaf and a decoder)
while [ "$(awk '/MemAvailable/ {print int($2/1048576)}' /proc/meminfo)" -lt 8 ]; do
  echo "run_picture: MemAvailable below 8 GiB, waiting" >&2
  sleep 30
done

exec flock "$LOCK" bash -c '
  set -euo pipefail
  if [ "${NO_BUILD:-0}" != 1 ]; then
    (cd "$0" && cargo build --release --offline -p voipc-share --example video_bench 2>&1 | tail -3)
  fi
  exec "$1" -I "$2/picture_matrix.py" --bench "$0/target/release/examples/video_bench" "${@:3}"
' "$ROOT" "$SQ/venv/bin/python" "$HERE" "$@"
