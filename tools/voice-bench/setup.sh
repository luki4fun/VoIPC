#!/usr/bin/env bash
# The voice bench's working directory: the Python venv and the downloaded assets.
#
#   tools/voice-bench/setup.sh
#
# Makes $VB/venv from requirements.txt (pinned) and fetches the assets listed in
# assets.sha256 into $VB/assets, checking each against its SHA-256. Anything already there
# is checked, not fetched again. $VB is $VOICE_BENCH_DIR, else <repo>/target/voice-bench.
# About 400 MB of speech clips plus 1.4 MB of DNSMOS models.
#
# Dev only. Never in CI: the clips are third-party data (CC BY 4.0) and CI must not
# depend on outside downloads. The `synthetic` matrix (run.sh) needs no assets.
set -euo pipefail

if [ -n "${CI:-}" ]; then
  echo "setup.sh: the voice bench is dev only, not for CI" >&2
  exit 1
fi

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
VB="${VOICE_BENCH_DIR:-$ROOT/target/voice-bench}"
mkdir -p "$VB/out" "$VB/tmp" "$VB/assets"
export TMPDIR="$VB/tmp"

# ── the venv ──────────────────────────────────────────────────────────────────
if [ ! -x "$VB/venv/bin/python" ]; then
  echo "setup: venv at $VB/venv"
  python3 -m venv "$VB/venv"
  "$VB/venv/bin/python" -I -m pip install --quiet -r "$HERE/requirements.txt"
else
  echo "setup: venv at $VB/venv is there (not touched)"
fi

# ── the assets ────────────────────────────────────────────────────────────────
tree_hash() { # dir -> hash of the sorted per-file hashes of its WAVs
  (cd "$1" && find . -type f -name '*.wav' | LC_ALL=C sort | xargs sha256sum | sha256sum | cut -d' ' -f1)
}

bad=0
while read -r kind path want count url; do
  case "$kind" in '' | '#'*) continue ;; esac
  dest="$VB/assets/$path"
  if [ "$kind" = file ]; then
    if [ ! -s "$dest" ]; then
      echo "setup: fetching $path"
      mkdir -p "$(dirname "$dest")"
      curl -fsSL --retry 3 -o "$dest.part" "$url"
      mv "$dest.part" "$dest"
    fi
    got=$(sha256sum "$dest" | cut -d' ' -f1)
  else
    if [ ! -d "$dest" ]; then
      echo "setup: fetching $path (a zip of about 150 MB)"
      # Downloaded data goes into its own empty directory and is only unpacked and hashed
      fetch="$(mktemp -d "$VB/tmp/fetch.XXXXXX")"
      curl -fsSL --retry 3 -o "$fetch/set.zip" "$url"
      mkdir -p "$fetch/x"
      "$VB/venv/bin/python" -I -m zipfile -e "$fetch/set.zip" "$fetch/x"
      mkdir -p "$(dirname "$dest")"
      mv "$fetch/x/$(basename "$path")" "$dest"
      rm -rf "$fetch"
    fi
    got=$(tree_hash "$dest")
    n=$(find "$dest" -type f -name '*.wav' | wc -l)
    if [ "$n" != "$count" ]; then
      echo "setup: $path has $n WAVs, expected $count" >&2
      bad=1
    fi
  fi
  if [ "$got" = "$want" ]; then
    echo "setup: $path ok"
  else
    echo "setup: $path FAILS its SHA-256 check (got $got)" >&2
    bad=1
  fi
done <"$HERE/assets.sha256"

if [ "$bad" != 0 ]; then
  echo "setup: some assets did not check out; remove them and run again" >&2
  exit 1
fi
echo "setup: ready in $VB"
