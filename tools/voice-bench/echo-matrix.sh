#!/usr/bin/env bash
# The echo canceller's own matrices (1.15 T2.1/T2.2/T2.7), next to run.sh's:
#   tools/voice-bench/echo-matrix.sh grid NAME   # full mode's echo grid (12 runs: echo delay 40/120/200 ms x
#                                                #   speaker drift 0/+100 ppm x vad/always) + its 3 drift600 talkers
#   tools/voice-bench/echo-matrix.sh long NAME   # 1300 s echo calls, speaker +100 and -100 ppm, 40 ms room
#                                                #   delay: past lead/drift, where 1.14 lost the canceller for good
# grid runs are scored by score.py as run.sh does (report.md, paired.py works on them). long runs are scored
# by echo_windows.py only (ERLE per minute, windows.json; PESQ over 22 minutes says nothing more), and their
# WAVs are deleted after.
#
# BENCH=/path/to/voice_bench runs another tree's binary (a BEFORE built by that tree's own run.sh), with
# NO_BUILD implied. SEED_OFFSET, JOBS, NO_DNSMOS as run.sh. Takes target/heavy.lock itself.
set -euo pipefail

MODE=${1:?grid|long}
NAME=${2:?NAME}
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
# l4f-audio's own repository, where the bench's examples live: a clone, by default beside
# this one at ../l4f-fix/l4f-audio. It builds with its own .cargo/config.toml (pinned libopus).
L4F_AUDIO=${L4F_AUDIO:-$ROOT/../l4f-fix/l4f-audio}
[ -f "$L4F_AUDIO/Cargo.toml" ] || { echo "no l4f-audio clone at $L4F_AUDIO (set L4F_AUDIO)" >&2; exit 1; }
MAIN=$(cd "$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || echo "$ROOT/.git")/.." && pwd)
VB=${VOICE_BENCH_DIR:-$ROOT/target/voice-bench}
PY="$VB/venv/bin/python -I"
OUT=$VB/out/echo-$MODE-$NAME
JOBS=${JOBS:-6}
[ "$MODE" = long ] && JOBS=${JOBS_LONG:-3}
LOCK=$MAIN/target/heavy.lock
export TMPDIR=$VB/tmp
export VB_ORT_THREADS=${VB_ORT_THREADS:-4}
export VOICE_BENCH_DIR=$VB
export CARGO_TARGET_DIR=$VB/build
export VB_OPUS_LINK="pinned (l4f-audiopus-sys)"
mkdir -p "$TMPDIR" "$OUT"

exec 9>"$LOCK"
echo "waiting for the heavy lock…" >&2
flock 9
while :; do
    avail=$(awk '/MemAvailable/ {print int($2/1048576)}' /proc/meminfo)
    [ "$avail" -ge 8 ] && break
    echo "MemAvailable ${avail} GiB < 8, waiting" >&2
    sleep 30
done

if [ -z "${BENCH:-}" ]; then
    BENCH=$CARGO_TARGET_DIR/release/examples/voice_bench
    if [ "${NO_BUILD:-0}" != 1 ]; then
        (cd "$L4F_AUDIO" && cargo build --release --example voice_bench)
    fi
fi
[ -x "$BENCH" ] || { echo "no bench binary at $BENCH" >&2; exit 1; }

LIST=$OUT/runs.txt
: >"$LIST"
add() { echo "$*" >>"$LIST"; }
case $MODE in
grid)
    for dl in 40 120 200; do
        for ppm in 0 100; do
            for mode in vad always; do
                add "echo-d$dl-p$ppm-$mode --echo --echo-delay-ms $dl --echo-gain-db -9 --echo-dev-ppm $ppm --mode $mode"
            done
        done
    done
    add "drift600-fast --mode always --seconds 600 --send-ppm 100 --recv-ppm -100"
    add "drift600-slow --mode always --seconds 600 --send-ppm -100 --recv-ppm 100"
    add "drift600-none --mode always --seconds 600"
    ;;
long)
    for ppm in 100 -100; do
        add "echo-long-p$ppm --echo --mode always --seconds 1300 --echo-delay-ms 40 --echo-gain-db -9 --echo-dev-ppm $ppm"
    done
    ;;
*)
    echo "usage: $0 grid|long NAME" >&2
    exit 2
    ;;
esac
if [ -n "${SEED_OFFSET:-}" ]; then
    awk -v off="$SEED_OFFSET" '{
        s = 1; out = ""
        for (i = 1; i <= NF; i++) {
            if ($i == "--seed") { s = $(i + 1); i++; continue }
            out = out (out == "" ? "" : " ") $i
        }
        print out " --seed " (s + off)
    }' "$LIST" >"$LIST.tmp" && mv "$LIST.tmp" "$LIST"
fi
cat >"$OUT/manifest.json" <<JSON
{"mode": "echo-$MODE", "name": "$NAME", "seed_offset": ${SEED_OFFSET:-0}, "runs": $(wc -l <"$LIST"),
 "bench": "$BENCH", "opus_version": "$("$BENCH" --opus-version)", "started": "$(date -Is)"}
JSON

one() {
    name=$1
    shift
    dir=$OUT/$name
    mkdir -p "$dir"
    "$BENCH" --out "$dir" "$@" 2>"$dir/bench.log" || { echo "BENCH FAILED $name" >&2; return 0; }
    if [ "$MODE" = long ]; then
        $PY "$ROOT/tools/voice-bench/echo_windows.py" "$dir" --win 60 --json "$dir/windows.json" >"$dir/windows.txt" \
            || echo "WINDOWS FAILED $name" >&2
    else
        dns=()
        [ "${NO_DNSMOS:-0}" = 1 ] && dns=(--no-dnsmos)
        $PY "$ROOT/tools/voice-bench/score.py" "$dir" --ref-cache "$OUT/.refcache" "${dns[@]}" 2>>"$dir/bench.log" \
            || echo "SCORE FAILED $name" >&2
    fi
    if [ "${KEEP_WAVS:-0}" != 1 ]; then rm -f "$dir"/*.wav; fi
    tail -n 1 "$dir/bench.log" >&2
}
export -f one
export OUT BENCH PY ROOT MODE
start=$(date +%s)
# shellcheck disable=SC2016
xargs -P "$JOBS" -L 1 bash -c 'one "$@"' _ <"$LIST"
echo "matrix done in $(( $(date +%s) - start )) s" >&2
if [ "$MODE" = grid ]; then
    $PY "$ROOT/tools/voice-bench/report.py" "$OUT" --out "$OUT/report.md" >/dev/null
    rm -rf "$OUT/.refcache"
fi
echo "$OUT" >&2
