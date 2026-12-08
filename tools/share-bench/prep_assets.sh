#!/usr/bin/env bash
# Share bench: the files the browser lane's sharer plays, made once from the scenes.
#   tools/share-bench/prep_assets.sh <scene> [none|flash-beep|stereo-test|film]
# <scene>.webm: the scene's video.mkv (FFV1 bgr0) as lossless VP9 4:4:4 (libvpx-vp9 -lossless 1,
# yuv444p), which Chromium plays in a <video>; the RGB->YUV->RGB round trip costs at most 2
# levels a channel (measured: mean under 1). The source path's own loss is measured in every
# picture run (score_source in score_timing.py / the PNGs). The WAVs are linked from the scenes'
# audio folder; film.wav is the film's soundtrack (48 kHz stereo PCM).
# Encoding takes the heavy lock (NO_LOCK=1: the caller holds it).
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
SQ="${SHARE_Q_DIR:-$ROOT/target/share-q}"
ASSETS="${ASSETS:-$SQ/assets}"
OUT="${BENCH_ASSETS:-$SQ/out/B2-assets}"
LOCK="${LOCK:-$ROOT/target/heavy.lock}"
SCENE="$1"
SOUND="${2:-none}"
mkdir -p "$OUT"
locked() { if [ "${NO_LOCK:-}" = 1 ]; then "$@"; else flock "$LOCK" "$@"; fi; }
if [ ! -s "$OUT/$SCENE.webm" ]; then
  echo "prep: $SCENE.webm (lossless VP9 4:4:4)"
  locked ffmpeg -hide_banner -loglevel error -y -i "$ASSETS/scenes/$SCENE/video.mkv" -c:v libvpx-vp9 \
    -lossless 1 -pix_fmt yuv444p -deadline realtime -cpu-used 8 -row-mt 1 -an -f webm "$OUT/$SCENE.webm.part"
  mv "$OUT/$SCENE.webm.part" "$OUT/$SCENE.webm"
fi
for w in "$ASSETS"/scenes/audio/*.wav; do ln -sfn "$w" "$OUT/$(basename "$w")"; done
if [ "$SOUND" = film ] && [ ! -s "$OUT/film.wav" ]; then
  locked ffmpeg -hide_banner -loglevel error -y -i "$ASSETS/film/bbb-150s-20s.mp4" -vn -ac 2 -ar 48000 \
    -c:a pcm_s16le "$OUT/film.wav"
fi
