#!/usr/bin/env bash
# The voice bench's CI gate (1.15 T5.3): the synthetic rows only (no downloaded assets,
# no Python, no scorer), checked on the bench's own deterministic counters by gate.mjs
# against gate-limits.json. Every run is bit-for-bit repeatable per seed, so a limit
# that moves is a change in the product, never noise.
#
#   tools/voice-bench/ci-gate.sh [OUT_DIR]        # builds the bench, runs, checks
#   NO_BUILD=1 BENCH=path/to/voice_bench tools/voice-bench/ci-gate.sh OUT_DIR
#   SEED_OFFSET=100 ...                           # the other seed sets (limits cover 0/100/200)
#
# CI calls this through tools/ci-run.sh. Locally it takes no lock of its own: run it under
# `flock target/heavy.lock`. The WAVs each run writes are deleted as soon as it is done.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OUT=${1:-$ROOT/target/voice-bench/gate}
OFF=${SEED_OFFSET:-0}
BENCH=${BENCH:-${CARGO_TARGET_DIR:-$ROOT/target}/release/examples/voice_bench}
JOBS=${JOBS:-4}

if [ "${NO_BUILD:-0}" != 1 ]; then
    (cd "$ROOT" && cargo build --release --locked --example voice_bench -p voipc-audio)
fi
[ -x "$BENCH" ] || { echo "no bench binary at $BENCH" >&2; exit 1; }

rm -rf "$OUT"
mkdir -p "$OUT"
# <name> <bench args>: the names gate-limits.json keys on
LIST=$OUT/runs.txt
for net in clean wifi loss3 ge5 loss10r tcpstall; do
    echo "synthetic-$net --net $net" >>"$LIST"
done
echo "synthetic-drift --seconds 120 --send-ppm 100 --recv-ppm -100" >>"$LIST"
for d in d480 d3072 d441; do echo "synthetic-$d --device $d" >>"$LIST"; done

one() {
    name=$1
    shift
    dir=$OUT/$name
    mkdir -p "$dir"
    "$BENCH" --out "$dir" --input synthetic --mode always --ns off --seed $((1 + OFF)) "$@" \
        2>"$dir/bench.log" || { echo "BENCH FAILED $name" >&2; tail -5 "$dir/bench.log" >&2; exit 1; }
    rm -f "$dir"/*.wav
}
export -f one
export OUT BENCH OFF
start=$(date +%s)
xargs -P "$JOBS" -L 1 bash -c 'one "$@"' _ <"$LIST"
echo "$(wc -l <"$LIST") runs in $(($(date +%s) - start)) s → $OUT" >&2

node "$ROOT/tools/voice-bench/gate.mjs" "$OUT" "$ROOT/tools/voice-bench/gate-limits.json"
