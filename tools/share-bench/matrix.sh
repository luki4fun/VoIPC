#!/usr/bin/env bash
# Share bench (B2): the live browser matrices, one command each.
#
#   tools/share-bench/matrix.sh quick [NAME]   16 rows, 15.5 min of lanes measured (plus lock waits)
#   tools/share-bench/matrix.sh full  [NAME]   every profile x scene, 92 rows, about 95 min (not run yet)
#
# Writes $SQ/out/B2-<mode>[-NAME]/<row>/ (lane_browser.sh's run dirs) and report.md /
# report.json there (report.py). Each row takes the heavy lock itself, so other jobs can run
# between rows; a row that fails is reported and the matrix goes on. ROWS="a b" runs only those.
set -uo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
SQ="${SHARE_Q_DIR:-$ROOT/target/share-q}"
PY="${PY:-$SQ/venv/bin/python}"
MODE="${1:-quick}"
NAME="${2:-}"
OUT="$SQ/out/B2-$MODE${NAME:+-$NAME}"
mkdir -p "$OUT"

CS=code-scroll-1920x1080-30
MO=motion-1920x1080-60
FB=flash-beep-1920x1080-30
# row name | profile | scene | env
rows=()
add() { rows+=("$1|$2|$3|${4:-}"); }
case "$MODE" in
  quick)
    for p in clean capped lossy5 burst tcp; do
      add "$p-code" "$p" "$CS"
      add "$p-motion" "$p" "$MO"
    done
    add clean-av clean "$FB"
    add capped-av capped "$FB"
    add clean-stereo clean "$CS" "SOUND=stereo-test"
    add lossy5-stereo lossy5 "$CS" "SOUND=stereo-test"
    add clean-code-noprobe clean "$CS" "PROBE=0"
    add clean-code-pic clean "$CS" "PIC_EVERY=30"
    ;;
  full)
    for p in clean capped lossy5 jitter burst tcp late two; do
      for s in code-scroll-1920x1080-30 slides-1920x1080-30 doc-typing-1920x1080-30 window-drag-1920x1080-60 \
        motion-1920x1080-60 colour-chart-1920x1200-30 colour-chart-2560x1080-30 still-1920x1080-30; do
        add "$p-${s%%-[0-9]*}-$(echo "$s" | grep -o '[0-9]*x[0-9]*')" "$p" "$s"
      done
      add "$p-av30" "$p" "$FB"
      add "$p-av60" "$p" flash-beep-1920x1080-60
    done
    for p in clean lossy5 capped; do
      add "$p-stereo" "$p" "$CS" "SOUND=stereo-test"
      add "$p-film" "$p" "$MO" "SOUND=film"
    done
    for r in 720 480; do add "clean-code-$r" clean "$CS" "RES=$r"; done
    add clean-code-noprobe clean "$CS" "PROBE=0"
    add clean-code-pic clean "$CS" "PIC_EVERY=30"
    add clean-motion-pic clean "$MO" "PIC_EVERY=60"
    add clean-chart-pic clean colour-chart-1920x1080-30 "PIC_EVERY=30"
    ;;
  *) sed -n '2,10p' "$0"; exit 2 ;;
esac

t0=$(date +%s)
n=0
for row in "${rows[@]}"; do
  IFS='|' read -r name profile scene envs <<< "$row"
  if [ -n "${ROWS:-}" ] && ! [[ " $ROWS " == *" $name "* ]]; then continue; fi
  n=$((n + 1))
  # wait for memory (bench brief: 8 GiB)
  while [ "$(awk '/MemAvailable/ {print int($2/1048576)}' /proc/meminfo)" -lt 8 ]; do sleep 10; done
  echo "=== $MODE row $n/${#rows[@]} $name ($(( $(date +%s) - t0 )) s in)"
  # shellcheck disable=SC2086
  env $envs "$SCRIPT_DIR/lane_browser.sh" "$profile" "$scene" "$OUT/$name" > "$OUT/$name.log" 2>&1 ||
    echo "row $name: exit $? (see $OUT/$name.log)"
  grep -E '^(timing|sound) ' "$OUT/$name.log" | cut -c1-400
done
"$PY" -I "$SCRIPT_DIR/report.py" "$OUT"
echo "matrix $MODE: $(( $(date +%s) - t0 )) s -> $OUT/report.md"
