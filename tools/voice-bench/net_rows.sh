#!/usr/bin/env bash
# Paired rows for the bad-network track (1.15.0 T3.3): the loss and burst rows
# of the full matrix (nets loss3, ge5, loss10r x speakers x clean/noisy x
# vad/always x 3 seeds), the device x ge5 rows, and the synthetic loss rows,
# run by a GIVEN bench binary on the three seed sets, scored as run.sh scores.
#
#   tools/voice-bench/net_rows.sh BENCH_BINARY NAME [EXTRA BENCH ARGS...]
#
# EXTRA args go to every run (e.g. `--protect dred`). ROWS=ge5 limits the nets
# (a space-separated list), INPUTS=clean the inputs, OFFSETS=0 the seed sets. Writes $VB/out/rows-NAME-s{0,100,200}/<run>/... ;
# compare with paired.py $VB/out/rows-BASE-s $VB/out/rows-NEW-s
# Takes the heavy lock itself. WAVs are deleted after scoring.
set -euo pipefail
BENCH=$1
NAME=$2
shift 2
EXTRA="$*"
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
MAIN=$(cd "$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir)/.." && pwd)
VB=${VOICE_BENCH_DIR:-$ROOT/target/voice-bench}
PY="$VB/venv/bin/python -I"
export TMPDIR=$VB/tmp VOICE_BENCH_DIR=$VB VB_ORT_THREADS=${VB_ORT_THREADS:-4}
mkdir -p "$TMPDIR"
NETS=${ROWS:-loss3 ge5 loss10r}

rows() {
    for spk in p232 p257; do
        for input in ${INPUTS:-clean noisy}; do
            for mode in vad always; do
                for net in $NETS; do
                    for s in 1 2 3; do
                        echo "$input-$spk-$net-$mode-s$s --input $input --speaker $spk --net $net --mode $mode --seed $s"
                    done
                done
            done
        done
    done
    if [ -z "${ROWS:-}" ]; then
        for d in d480 d1024 d2048 d3072 d441; do echo "dev-$d-ge5 --device $d --net ge5"; done
    fi
    for net in $NETS; do
        echo "synthetic-$net --input synthetic --net $net --mode always --ns off"
    done
}

exec 9>"$MAIN/target/heavy.lock"
echo "waiting for the heavy lock…" >&2
flock 9
one() {
    name=$1
    shift
    dir=$OUT/$name
    mkdir -p "$dir"
    # shellcheck disable=SC2086
    "$BENCH" --out "$dir" "$@" $EXTRA 2>"$dir/bench.log" || { echo "BENCH FAILED $name" >&2; return 0; }
    $PY "$ROOT/tools/voice-bench/score.py" "$dir" --ref-cache "$OUT/.refcache" --no-dnsmos \
        2>>"$dir/bench.log" || echo "SCORE FAILED $name" >&2
    rm -f "$dir"/*.wav
}
export -f one
export BENCH PY ROOT EXTRA
for off in ${OFFSETS:-0 100 200}; do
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
