#!/usr/bin/env bash
# DRED packets play as plain voice where nothing reads DRED (1.15.0, T3.3). A 1.15 talker
# on a lossy path sends DRED in the Opus padding of its voice packets (200 bytes, the
# burst-protection step). A 1.14 desktop or Android listener decodes with crates.io
# audiopus_sys 0.2.2's vendored libopus (what the 1.14 releases linked), a browser with
# rusty-opus (crates/voipc-opus-wasm); neither knows DRED. This makes 20 s of packets in
# each step with the app's encoder (examples/dred_dump.rs), decodes them with the pinned
# libopus and with both older decoders (dred_compat/), and compares: no packet refused, and
# the same audio.
#
#   tools/voice-bench/dred_compat.sh
#
# Takes the heavy lock itself. Output: $VB/out/dred-compat/{fec,dred}/ (deleted but for
# the summary unless KEEP=1).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
# l4f-audio's own repository, where the bench's examples live: a clone, by default beside
# this one at ../l4f-fix/l4f-audio. It builds with its own .cargo/config.toml (pinned libopus).
L4F_AUDIO=${L4F_AUDIO:-$ROOT/../l4f-fix/l4f-audio}
[ -f "$L4F_AUDIO/Cargo.toml" ] || { echo "no l4f-audio clone at $L4F_AUDIO (set L4F_AUDIO)" >&2; exit 1; }
MAIN=$(cd "$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir)/.." && pwd)
VB=${VOICE_BENCH_DIR:-$ROOT/target/voice-bench}
OUT=$VB/out/dred-compat
export TMPDIR=$VB/tmp
mkdir -p "$TMPDIR" "$OUT"

exec 9>"$MAIN/target/heavy.lock"
echo "waiting for the heavy lock…" >&2
flock 9
(cd "$L4F_AUDIO" && CARGO_TARGET_DIR=$VB/build cargo build --release --example dred_dump)
# The vendored libopus, as the 1.14 releases built it (no pkg-config, static)
(cd "$ROOT/tools/voice-bench/dred_compat" && OPUS_STATIC=1 OPUS_NO_PKG=1 \
    CMAKE_POLICY_VERSION_MINIMUM=3.5 CARGO_TARGET_DIR=$VB/build-compat cargo build --release)
for step in fec dred; do
    "$VB/build/release/examples/dred_dump" --out "$OUT/$step" --step "$step" --seconds 20
    "$VB/build-compat/release/dred-compat" "$OUT/$step"
done
"$VB/venv/bin/python" -I - "$OUT" <<'PY' | tee "$OUT/summary.txt"
import sys, numpy as np
out = sys.argv[1]
def snr(a, b):
    n = min(len(a), len(b)); a, b = a[:n].astype(np.float64), b[:n].astype(np.float64)
    e = np.sum((a - b) ** 2)
    return float("inf") if e == 0 else 10 * np.log10(np.sum(a ** 2) / e)
for step in ("fec", "dred"):
    pinned = np.fromfile(f"{out}/{step}/pinned.f32", dtype="<f4")
    for other in ("old", "browser"):
        x = np.fromfile(f"{out}/{step}/{other}.f32", dtype="<f4")
        print(f"{step:5} {other:8} frames {len(x) // 960:5}  SNR against the pinned decode {snr(pinned, x):7.1f} dB  rms {np.sqrt(np.mean(x.astype(np.float64) ** 2)):.4f} (pinned {np.sqrt(np.mean(pinned.astype(np.float64) ** 2)):.4f})")
PY
if [ "${KEEP:-0}" != 1 ]; then
    rm -f "$OUT"/*/*.f32 "$OUT"/*/packets.bin
fi
