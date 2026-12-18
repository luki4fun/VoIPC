#!/usr/bin/env bash
# Push-to-talk per press, cold (1.14: a device and a chain per press) against
# warm (1.15: one chain for the call, sent by capture time), paired on the
# same scenes (FA-2 e8): one press per phrase.
#
#   tools/voice-bench/ptt_press.sh NAME        # SEED_OFFSET=0|100|200
#
# Writes $VB/out/ptt-NAME/<scene>-<cold|warm>/ (scores.json, counters.json,
# press.json) and press.md (the paired table needs all three seed sets:
# ptt_press.py table $VB/out/ptt-NAME_PREFIX). Takes the heavy lock itself.
set -euo pipefail
NAME=${1:?name}
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
# l4f-audio's own repository, where the bench's examples live: a clone, by default beside
# this one at ../l4f-fix/l4f-audio. It builds with its own .cargo/config.toml (pinned libopus).
L4F_AUDIO=${L4F_AUDIO:-$ROOT/../l4f-fix/l4f-audio}
[ -f "$L4F_AUDIO/Cargo.toml" ] || { echo "no l4f-audio clone at $L4F_AUDIO (set L4F_AUDIO)" >&2; exit 1; }
MAIN=$(cd "$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || echo "$ROOT/.git")/.." && pwd)
VB=${VOICE_BENCH_DIR:-$ROOT/target/voice-bench}
PY="$VB/venv/bin/python -I"
OUT=$VB/out/ptt-$NAME
JOBS=${JOBS:-6}
OFF=${SEED_OFFSET:-0}
export TMPDIR=$VB/tmp VB_ORT_THREADS=${VB_ORT_THREADS:-4} VOICE_BENCH_DIR=$VB
export CARGO_TARGET_DIR=$VB/build
BENCH=$CARGO_TARGET_DIR/release/examples/voice_bench
mkdir -p "$TMPDIR" "$OUT"

exec 9>"$MAIN/target/heavy.lock"
flock 9
while :; do
    avail=$(awk '/MemAvailable/ {print int($2/1048576)}' /proc/meminfo)
    [ "$avail" -ge 8 ] && break
    echo "MemAvailable ${avail} GiB < 8, waiting" >&2
    sleep 30
done
if [ "${NO_BUILD:-0}" != 1 ]; then
    (cd "$L4F_AUDIO" && cargo build --release --example voice_bench)
fi

seed=$((1 + OFF))
LIST=$OUT/runs.txt
: >"$LIST"
for mode in cold warm; do
    m="--mode ptt-$mode --seed $seed"
    # noisy room, the key down 200 ms before each phrase and up 200 ms after
    echo "noisy-$mode --input noisy $m --ptt 200,200,20" >>"$LIST"
    # loudspeakers: the far end plays into the microphone
    echo "echo-$mode --echo $m --ptt 200,200,20" >>"$LIST"
    # clean speech, the default press (verify-fa2: cold beat warm here with DTX on)
    echo "clean-$mode $m --ptt 200,200,20" >>"$LIST"
    # a device that needs 100 ms to open, the key down with the phrase
    echo "slow-$mode $m --ptt 0,200,100" >>"$LIST"
    # a quick release: 10 ms after the last sound (the phrase mark is 50 ms after it)
    echo "release-$mode $m --ptt 200,-40,20" >>"$LIST"
    # the first press of a session: the device's first open takes 420 ms here
    echo "first-$mode $m --ptt 200,200,20,420" >>"$LIST"
done

one() {
    name=$1
    shift
    dir=$OUT/$name
    mkdir -p "$dir"
    "$BENCH" --out "$dir" "$@" 2>"$dir/bench.log" || { echo "BENCH FAILED $name" >&2; return 0; }
    $PY "$ROOT/tools/voice-bench/score.py" "$dir" --ref-cache "$OUT/.refcache" 2>>"$dir/bench.log" \
        || echo "SCORE FAILED $name" >&2
    $PY "$ROOT/tools/voice-bench/ptt_press.py" press "$dir" >"$dir/press.json" 2>>"$dir/bench.log" \
        || echo "PRESS FAILED $name" >&2
    if [ "${KEEP_WAVS:-0}" != 1 ]; then rm -f "$dir"/*.wav; fi
}
export -f one
export OUT BENCH PY ROOT
xargs -P "$JOBS" -L 1 bash -c 'one "$@"' _ <"$LIST"
echo "done: $OUT" >&2
