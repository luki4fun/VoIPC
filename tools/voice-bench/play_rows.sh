#!/usr/bin/env bash
# Paired rows outside the quick matrix (the T1 playout track): the stall and
# burst rows of the full matrix, and B3's mixer-stall control, run by a GIVEN
# bench binary on the three seed sets, scored as run.sh scores.
#
#   tools/voice-bench/play_rows.sh BENCH_BINARY NAME
#
# BENCH_BINARY is a voice_bench built by run.sh (the owner's tree for the
# BEFORE, this tree for the AFTER: build it first, e.g. with run.sh). Writes
# $VB/out/rows-NAME-s{0,100,200}/<run>/... ; compare with
#   paired.py $VB/out/rows-BASE-s $VB/out/rows-NEW-s
# Takes the heavy lock itself. WAVs are deleted after scoring.
set -euo pipefail
BENCH=$1
NAME=$2
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
MAIN=$(cd "$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir)/.." && pwd)
VB=${VOICE_BENCH_DIR:-$ROOT/target/voice-bench}
PY="$VB/venv/bin/python -I"
export TMPDIR=$VB/tmp VOICE_BENCH_DIR=$VB VB_ORT_THREADS=${VB_ORT_THREADS:-4}
mkdir -p "$TMPDIR"

rows() {
    for net in tcpstall ge5; do
        for spk in p232 p257; do
            for mode in vad always; do
                for s in 1 2 3; do
                    echo "$spk-$net-$mode-s$s --speaker $spk --net $net --mode $mode --seed $s"
                done
            done
        done
    done
    # B3's mixer-stall control (bench-B3 h.): holes in loud speech on seed 1
    echo "stall-d480 --device d480 --mixer-stall 17.544:150,23.397:150,30.808:150 --seed 1"
    echo "stall-d1024 --device d1024 --mixer-stall 17.566:150,23.418:150,31.8:150 --seed 1"
}

exec 9>"$MAIN/target/heavy.lock"
echo "waiting for the heavy lock…" >&2
flock 9
one() {
    name=$1
    shift
    dir=$OUT/$name
    mkdir -p "$dir"
    "$BENCH" --out "$dir" "$@" 2>"$dir/bench.log" || { echo "BENCH FAILED $name" >&2; return 0; }
    $PY "$ROOT/tools/voice-bench/score.py" "$dir" --ref-cache "$OUT/.refcache" --no-dnsmos \
        2>>"$dir/bench.log" || echo "SCORE FAILED $name" >&2
    rm -f "$dir"/*.wav
}
export -f one
export BENCH PY ROOT
for off in 0 100 200; do
    OUT=$VB/out/rows-$NAME-s$off
    export OUT
    mkdir -p "$OUT"
    rows | awk -v off="$off" '{
        s = 1; out = ""
        for (i = 1; i <= NF; i++) {
            if ($i == "--seed") { s = $(i + 1); i++; continue }
            out = out (out == "" ? "" : " ") $i
        }
        print out " --seed " (s + off)
    }' >"$OUT/runs.txt"
    # shellcheck disable=SC2016
    xargs -P "${JOBS:-6}" -L 1 bash -c 'one "$@"' _ <"$OUT/runs.txt"
    rm -rf "$OUT/.refcache"
    echo "$OUT" >&2
done
