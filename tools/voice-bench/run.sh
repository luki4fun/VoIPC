#!/usr/bin/env bash
# The voice bench's matrix runner (offline native pipeline, virtual time).
#
#   tools/voice-bench/run.sh quick|full|synthetic [NAME]
#
# quick:     ~30 runs of 60 s (120 s for drift): every network profile, the
#            devices, noisy + NS, echo, drift, a codec ceiling, 3 seeds on
#            two scenarios. About 2-3 min wall here.
# full:      ~190 runs: nets x speakers x clean/noisy x vad/always x 3
#            seeds, devices x nets, an echo grid, 10-minute drift talkers.
# synthetic: needs no downloaded assets (CI candidate).
#
# Takes the heavy lock itself (do NOT wrap it in flock: cargo would wait on
# its own lock). Output: $VB/out/<mode>-<NAME>/<run>/{counters,timeline,
# scores,manifest}.json, report.md and manifest.json for the matrix. WAVs are
# deleted after scoring unless KEEP_WAVS=1 (every run is deterministic per
# seed: re-run one to listen); HASH_WAVS=1 keeps their SHA-256 in wavs.sha256.
# JOBS (default 6) runs in parallel.
# SEED_OFFSET=K shifts every seed by K (compare paired on K = 0, 100, 200).
#
# $VB is $VOICE_BENCH_DIR, else <repo>/target/voice-bench (venv, assets, out,
# tmp, build); tools/voice-bench/setup.sh makes the venv and the assets.
# Dev only, never in CI.
set -euo pipefail

MODE=${1:-quick}
NAME=${2:-$(date +%Y%m%d-%H%M)}
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
# l4f-audio's own repository, where the bench's examples live: a clone, by default beside
# this one at ../l4f-fix/l4f-audio. It builds with its own .cargo/config.toml (pinned libopus).
L4F_AUDIO=${L4F_AUDIO:-$ROOT/../l4f-fix/l4f-audio}
[ -f "$L4F_AUDIO/Cargo.toml" ] || { echo "no l4f-audio clone at $L4F_AUDIO (set L4F_AUDIO)" >&2; exit 1; }
# The main checkout (a worktree shares its heavy lock)
MAIN=$(cd "$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || echo "$ROOT/.git")/.." && pwd)
VB=${VOICE_BENCH_DIR:-$ROOT/target/voice-bench}
PY="$VB/venv/bin/python -I"
OUT=$VB/out/$MODE-$NAME
JOBS=${JOBS:-6}
LOCK=$MAIN/target/heavy.lock
export TMPDIR=$VB/tmp
export VB_ORT_THREADS=${VB_ORT_THREADS:-4}
export VOICE_BENCH_DIR=$VB

# ── libopus: the library the bench links. THE ONE PLACE TO SWITCH IT. ──────
# Since 1.15.0 every build links one pinned libopus (l4f-audiopus-sys,
# a [patch.crates-io] in the workspace): the app on every host and this bench
# alike. The patched crate reads no OPUS_* variable and never asks pkg-config,
# so nothing is set here. The bench keeps its own target dir.
OPUS_LINK="pinned (l4f-audiopus-sys)"
export CARGO_TARGET_DIR=$VB/build
# ─────────────────────────────────────────────────────────────────────────────
export VB_OPUS_LINK=$OPUS_LINK
BENCH=$CARGO_TARGET_DIR/release/examples/voice_bench

[ -x "$VB/venv/bin/python" ] || { echo "no venv at $VB/venv: tools/voice-bench/setup.sh" >&2; exit 1; }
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

# NO_BUILD=1 runs the binary already built (paired runs on one build)
if [ "${NO_BUILD:-0}" != 1 ]; then
    (cd "$L4F_AUDIO" && cargo build --release --example voice_bench)
fi
[ -x "$BENCH" ] || { echo "no bench binary at $BENCH" >&2; exit 1; }

# one line per run: <name> <bench args…>
LIST=$OUT/runs.txt
: >"$LIST"
add() { echo "$*" >>"$LIST"; }

case $MODE in
quick)
    for net in clean wifi loss3 ge5 loss10r tcpstall; do
        add "clean-$net-vad --net $net"
    done
    for s in 2 3; do
        add "clean-clean-vad-s$s --seed $s"
        add "clean-loss3-vad-s$s --net loss3 --seed $s"
    done
    add "clean-clean-always --mode always"
    add "clean-clean-ptt --mode ptt-held"
    for d in d480 d2048 d3072 d441; do add "clean-clean-$d --device $d"; done
    add "p257-clean-vad --speaker p257"
    add "p257-ge5-vad --speaker p257 --net ge5"
    add "noisy-clean-vad-ns --input noisy"
    add "noisy-clean-vad-nsoff --input noisy --ns off"
    add "noisy-clean-always-ns --input noisy --mode always"
    add "echo-clean-vad --echo"
    add "echo-clean-always --echo --mode always"
    add "echo-drift-always --echo --mode always --echo-dev-ppm 100"
    add "drift-fast-sender --mode always --seconds 120 --send-ppm 100 --recv-ppm -100"
    add "drift-slow-sender --mode always --seconds 120 --send-ppm -100 --recv-ppm 100"
    add "synthetic-loss3-always --input synthetic --net loss3 --mode always --ns off"
    # calibration: the app's codec path with NS off, and the bare codec
    add "ceiling-app-always-nsoff --mode always --ns off"
    add "ceiling-codec-only --mode always --ns off --diag no-aec,no-dtx"
    ;;
full)
    for spk in p232 p257; do
        for input in clean noisy; do
            for mode in vad always; do
                for net in clean wifi loss3 ge5 loss10r tcpstall; do
                    for s in 1 2 3; do
                        add "$input-$spk-$net-$mode-s$s --input $input --speaker $spk --net $net --mode $mode --seed $s"
                    done
                done
            done
        done
    done
    for d in d480 d1024 d2048 d3072 d441; do
        for net in clean wifi ge5; do add "dev-$d-$net --device $d --net $net"; done
    done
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
    for net in clean wifi loss3 ge5 loss10r tcpstall; do
        add "synthetic-$net --input synthetic --net $net --mode always --ns off"
    done
    add "ceiling-app-always-nsoff --mode always --ns off"
    add "ceiling-codec-only --mode always --ns off --diag no-aec,no-dtx"
    ;;
synthetic)
    for net in clean wifi loss3 ge5 loss10r tcpstall; do
        add "synthetic-$net --input synthetic --net $net --mode always --ns off"
    done
    add "synthetic-drift --input synthetic --mode always --ns off --seconds 120 --send-ppm 100 --recv-ppm -100"
    for d in d480 d3072 d441; do add "synthetic-$d --input synthetic --mode always --ns off --device $d"; done
    ;;
*)
    echo "usage: $0 quick|full|synthetic [NAME]" >&2
    exit 2
    ;;
esac

# SEED_OFFSET=K (B3): every run's seed (default 1) becomes seed + K, for a
# second matrix with other tracks, networks and schedules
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

n=$(wc -l <"$LIST")
# The matrix manifest: what was measured, on which tree, linked to which libopus
# (each run's manifest.json also carries the version string the binary reports)
git_rev=$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)
git_dirty=$(git -C "$ROOT" status --porcelain -- crates client/src-tauri tools/voice-bench 2>/dev/null | wc -l)
# The crate that builds libopus says which one (its version carries "+opus.X.Y.Z")
sys_version=$(awk '/^name = "audiopus_sys"$/ { getline; gsub(/"/, "", $3); print $3 }' "$ROOT/Cargo.lock")
cat >"$OUT/manifest.json" <<JSON
{"mode": "$MODE", "name": "$NAME", "seed_offset": ${SEED_OFFSET:-0}, "runs": $n,
 "git": "$git_rev", "dirty_files": $git_dirty, "opus_link": "$OPUS_LINK",
 "opus_version": "$("$BENCH" --opus-version)", "audiopus_sys": "$sys_version",
 "started": "$(date -Is)"}
JSON
echo "$n runs → $OUT (JOBS=$JOBS)" >&2

one() {
    name=$1
    shift
    dir=$OUT/$name
    mkdir -p "$dir"
    "$BENCH" --out "$dir" "$@" 2>"$dir/bench.log" || { echo "BENCH FAILED $name" >&2; return 0; }
    dns=()
    [ "${NO_DNSMOS:-0}" = 1 ] && dns=(--no-dnsmos)
    $PY "$ROOT/tools/voice-bench/score.py" "$dir" --ref-cache "$OUT/.refcache" "${dns[@]}" 2>>"$dir/bench.log" \
        || echo "SCORE FAILED $name" >&2
    # HASH_WAVS=1: keep each WAV's SHA-256 (wavs.sha256), to prove a refactor byte-equal
    if [ "${HASH_WAVS:-0}" = 1 ]; then (cd "$dir" && sha256sum -- *.wav >wavs.sha256); fi
    if [ "${KEEP_WAVS:-0}" != 1 ]; then rm -f "$dir"/*.wav; fi
    tail -n 1 "$dir/bench.log" >&2
}
export -f one
export OUT BENCH PY ROOT
start=$(date +%s)
# shellcheck disable=SC2016
xargs -P "$JOBS" -L 1 bash -c 'one "$@"' _ <"$LIST"
echo "matrix done in $(( $(date +%s) - start )) s" >&2

$PY "$ROOT/tools/voice-bench/report.py" "$OUT" --out "$OUT/report.md" >/dev/null
rm -rf "$OUT/.refcache"
echo "$OUT/report.md" >&2
