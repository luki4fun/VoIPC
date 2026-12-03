#!/usr/bin/env bash
# Voice bench, browser live lane (B2): what a listener hears in the browser client, over the
# real relay with real E2E, from a known speech input.
#
#   tools/voice-bench/live-browser.sh <clean|jitter|lossy5|burst> [run-number]
#
# One relay and two headless Chromium processes in a private network namespace (no sudo:
# unshare --user --net), with the profile's netem on its loopback:
#   clean   no qdisc
#   jitter  delay 40ms 25ms distribution paretonormal
#   lossy5  delay 40ms 20ms loss 5%            (CI's lossy lane)
#   burst   loss gemodel 1% 30% 70% 0.1%       (Gilbert-Elliott bursts)
# Loopback is one device, so every packet crosses the qdisc once per hop, and voice makes two
# hops (alice -> relay -> bob): twice the delay, and about twice the loss, of one setting.
#
# alice (talker) has Chromium's fake microphone play the conversation track
# (--use-file-for-fake-audio-capture=ref.wav%noloop, her browser only) and holds push-to-talk
# for the whole file; bob (listener) never transmits, so his microphone is never opened.
# The pages run the self-test in bench mode (?selftest=1&bench=1, client/src/web/selftest-bench.ts):
# no voice effects, bob's mixer-worklet output tapped after its limiter, alice's sent frames
# recorded. Both are pulled over DevTools once the qdisc is gone.
#
# Writes $VB/out/live-browser/<profile>-<n>/ ($VB: $VOICE_BENCH_DIR, else <repo>/target/voice-bench):
#   ref.wav        the exact file alice's fake microphone played (48 kHz mono PCM_16)
#   out.wav        bob's mixer output from 1 s before alice's talk to 2 s after it (PCM_16)
#   sent.wav       what alice's capture worklet handed her encoder (after the browser's own
#                  AEC/NS/AGC), PCM_16
#   manifest.json  profile, timing, alignment, latency estimate, the worklet's frame counters,
#                  sanity checks, the track's clip list
#   lane/          the two pages' SELFTEST lines and the relay log
#
# Environment:
#   VOICE_BENCH_DIR  the bench's dev directory (default: <repo>/target/voice-bench): venv,
#                  assets, out/, tmp/ (tools/voice-bench/setup.sh makes the venv and assets)
#   BENCH_APM=0    ask alice's getUserMedia for no AEC/NS/AGC (default: what the app asks)
#   BENCH_SECONDS  track length (default 45; the track is rebuilt when it differs)
#   CHROME         Chromium binary
#   PORT           relay port (default 19987; the namespace is private, so no clash)
#   KEEP_RAW=1     keep the pulled raw-tap/raw-sent files, so live-browser-post.py can run again
#   NOISE=demand|fan  alice's microphone plays the track plus a noise bed (live-browser-noise.py;
#                  built once into the track dir); ref.wav stays the clean track, so the scores
#                  are against clean speech; the run is named <profile>-<NOISE><NOISE_SNR>-<n>.
#                  The pauses_quiet and sent_is_ref checks fail by design on a noisy run
#   NOISE_SNR      the bed's level under the active speech level, dB (default 10)
#
# Prerequisites: VOIPC_SELFTEST=1 npm run web (a selftest bundle in client/dist-web and the
# relay built with it), the venv at $VB/venv (numpy, scipy, soundfile), the clean clips at
# $VB/assets/raw/clean_testset_wav, chromium, node 22, openssl, unshare + tc (iproute2).
# Takes target/heavy.lock of the main checkout for the browser part (one heavy job at a time).
# Firefox is not supported: its fake microphone cannot play a file.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
MAIN="$(cd "$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir)/.." && pwd)"
VB="${VOICE_BENCH_DIR:-$ROOT/target/voice-bench}"
PY="$VB/venv/bin/python"
export TMPDIR="${TMPDIR:-$VB/tmp}"
PORT="${PORT:-19987}"

qdisc_of() {
  case "$1" in
    clean) echo "" ;;
    jitter) echo "delay 40ms 25ms distribution paretonormal" ;;
    lossy5) echo "delay 40ms 20ms loss 5%" ;;
    burst) echo "loss gemodel 1% 30% 70% 0.1%" ;;
    *) return 1 ;;
  esac
}

# ── Inner part: inside the namespace, under the lock ─────────────────────────────────────
if [ "${1:-}" = --inner ]; then
  PROFILE="$2"
  RUN="$3"
  QDISC="$(qdisc_of "$PROFILE")"
  LANE="$RUN/lane"
  mkdir -p "$LANE"
  WORK="$(mktemp -d)"
  declare -a pids=()
  # shellcheck disable=SC2329
  cleanup() {
    for p in "${pids[@]}"; do kill "$p" 2>/dev/null || true; done
    wait 2>/dev/null || true
    rm -rf "$WORK" 2>/dev/null || true
  }
  trap cleanup EXIT
  ip link set lo up
  if [ -n "$QDISC" ]; then
    # shellcheck disable=SC2086
    tc qdisc add dev lo root netem $QDISC
  fi
  t_start=$(date +%s.%N)

  # The relay's certificate as test-web.sh makes it: a throwaway CA and a 2-day EC leaf
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \
    -keyout "$WORK/ca.key" -out "$WORK/ca.crt" -days 2 -nodes \
    -subj "/CN=voipc-bench-ca" -addext "basicConstraints=critical,CA:TRUE" \
    -addext "keyUsage=critical,keyCertSign" 2>/dev/null
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \
    -keyout "$WORK/server.key" -out "$WORK/server.csr" -nodes -subj "/CN=voipc-bench" 2>/dev/null
  openssl x509 -req -in "$WORK/server.csr" -CA "$WORK/ca.crt" -CAkey "$WORK/ca.key" \
    -CAcreateserial -out "$WORK/leaf.crt" -days 2 \
    -extfile <(printf "subjectAltName=DNS:localhost,IP:127.0.0.1\nextendedKeyUsage=serverAuth\nbasicConstraints=critical,CA:FALSE\n") 2>/dev/null
  cat "$WORK/leaf.crt" "$WORK/ca.crt" > "$WORK/server.crt"
  printf '[\n  { "name": "lobby-chat", "text": true, "auto_join": true }\n]\n' > "$WORK/channels.json"
  printf 'cert_path = "server.crt"\nkey_path = "server.key"\n' > "$WORK/server.toml"
  # The relay's defaults otherwise (group key on, no TCP fallback): the default voice path
  (cd "$WORK" && exec "$ROOT/target/release/voipc-server" --config server.toml --host 127.0.0.1 \
    --tcp-port "$PORT" --udp-port "$PORT" --cert server.crt --key server.key --channels channels.json \
    > "$LANE/server.log" 2>&1) &
  pids+=($!)
  for _ in $(seq 1 100); do
    curl -sk --http2-prior-knowledge "https://127.0.0.1:$PORT/wt.json" 2>/dev/null | grep -q '"hash"' && break
    sleep 0.2
  done
  curl -sk --http2-prior-knowledge "https://127.0.0.1:$PORT/wt.json" 2>/dev/null | grep -q '"hash"' ||
    { echo "relay did not come up"; cat "$LANE/server.log"; exit 1; }

  # Two Chromium processes: the file microphone reaches alice's only. No audio output device
  # (--disable-audio-output: a fake output clocks the AudioContext), so nothing plays aloud
  # and no real device's timing is in the measurement.
  declare -A cdp
  boot() { # name port extra-flag...
    local name="$1" port="$2"
    shift 2
    "$CHROME" --headless=new --no-sandbox --disable-gpu --ignore-certificate-errors \
      --use-fake-ui-for-media-stream --use-fake-device-for-media-stream "$@" \
      --disable-audio-output --autoplay-policy=no-user-gesture-required \
      --enable-logging=stderr --v=0 --remote-debugging-port="$port" \
      --user-data-dir="$WORK/profile-$name" about:blank > /dev/null 2> "$WORK/$name.log" &
    pids+=($!)
    cdp[$name]=$port
  }
  boot alice 9231 "--use-file-for-fake-audio-capture=$MIC%noloop"
  boot bob 9232
  open_page() { # cdp-port url
    for _ in $(seq 1 150); do
      curl -sf "http://127.0.0.1:$1/json/version" > /dev/null 2>&1 && break
      sleep 0.2
    done
    node --input-type=module -e '
      const [port, url] = process.argv.slice(1);
      const tab = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find((t) => t.type === "page");
      const ws = new WebSocket(tab.webSocketDebuggerUrl);
      ws.onopen = () => ws.send(JSON.stringify({ id: 1, method: "Page.navigate", params: { url } }));
      ws.onmessage = () => { ws.close(); process.exit(0); };
      setTimeout(() => process.exit(1), 30000);
    ' "$1" "$2"
  }
  wait_line() { # file pattern seconds
    local end=$(($(date +%s) + $3))
    until grep -qa "$2" "$1" 2>/dev/null; do
      [ "$(date +%s)" -lt "$end" ] || return 1
      sleep 0.2
    done
  }
  base="https://127.0.0.1:$PORT/?selftest=1&bench=1&channel=bench&talk_ms=$TALK_MS&duration=$DURATION"
  # Chrome's certificate verifier changes once in its first second; a page loaded then can fail
  # (test-web.sh): the page comes once the relay is up, which is later than that already
  open_page "${cdp[alice]}" "$base&name=alice&role=talker$APM_PARAM"
  wait_line "$WORK/alice.log" 'SELFTEST early-chat-sent' 60 ||
    { echo "alice never got into her channel"; grep -ao 'SELFTEST .*' "$WORK/alice.log" | tail -5; exit 1; }
  open_page "${cdp[bob]}" "$base&name=bob&role=listener"
  t_bob=$(date +%s.%N)
  ok=1
  wait_line "$WORK/bob.log" 'SELFTEST bench-ready' $((DURATION / 1000 + 40)) || { echo "bob never finished"; ok=0; }
  wait_line "$WORK/alice.log" 'SELFTEST bench-ready' 20 || { echo "alice never finished"; ok=0; }
  t_done=$(date +%s.%N)
  # The measurement is over: the pull goes over an unshaped loopback
  if [ -n "$QDISC" ]; then tc -s qdisc show dev lo > "$LANE/qdisc-stats.txt" 2>&1 || true; tc qdisc del dev lo root; fi
  node "$SCRIPT_DIR/live-browser-pull.mjs" "${cdp[bob]}" tap "$RUN/raw-tap" || ok=0
  node "$SCRIPT_DIR/live-browser-pull.mjs" "${cdp[alice]}" sent "$RUN/raw-sent" || ok=0
  for n in alice bob; do
    grep -ao 'SELFTEST .*' "$WORK/$n.log" | sed 's/", source:.*$//' > "$LANE/$n.txt" || true
    # The browser's own warnings and errors about audio, if any
    grep -aiE 'audio|webrtc|opus|worklet' "$WORK/$n.log" | grep -av 'SELFTEST' | tail -40 > "$LANE/$n-browser.txt" || true
  done
  printf '{"t_start":%s,"t_bob":%s,"t_done":%s,"t_pulled":%s}\n' "$t_start" "$t_bob" "$t_done" "$(date +%s.%N)" > "$LANE/times.json"
  [ "$ok" = 1 ]
  exit $?
fi

# ── Outer part ─────────────────────────────────────────────────────────────────────────
PROFILE="${1:-}"
qdisc_of "$PROFILE" > /dev/null 2>&1 || { sed -n '2,40p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
CHROME="${CHROME:-$(command -v chromium || command -v chromium-browser || command -v google-chrome || true)}"
[ -n "$CHROME" ] || { echo "no chromium found (set CHROME=...)"; exit 1; }
[ -x "$ROOT/target/release/voipc-server" ] || { echo "no relay: VOIPC_SELFTEST=1 npm run web first"; exit 1; }
grep -qs SELFTEST "$ROOT"/client/dist-web/assets/*.js ||
  { echo "client/dist-web has no self-test: VOIPC_SELFTEST=1 npm run web"; exit 1; }
grep -qs bench-tap "$ROOT"/client/dist-web/assets/*.js ||
  { echo "client/dist-web has no bench tap: rebuild with VOIPC_SELFTEST=1 npm run web"; exit 1; }
[ -x "$PY" ] || { echo "no venv at $VB/venv"; exit 1; }
mkdir -p "$TMPDIR" "$VB/out/live-browser"

# The track, built once and kept (same seed, same file)
TRACK="$VB/out/live-browser/track"
SECONDS_WANT="${BENCH_SECONDS:-45}"
if [ ! -s "$TRACK/ref.wav" ] || ! grep -q "\"seconds_asked\": $SECONDS_WANT\b" "$TRACK/asked.json" 2>/dev/null; then
  "$PY" -I "$SCRIPT_DIR/live-browser-track.py" --clips "$VB/assets/raw/clean_testset_wav" \
    --out "$TRACK" --seconds "$SECONDS_WANT"
  printf '{"seconds_asked": %s}\n' "$SECONDS_WANT" > "$TRACK/asked.json"
fi
TRACK_S=$("$PY" -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["seconds"])' "$TRACK/track.json")

MIC="$TRACK/ref.wav"
NAME="$PROFILE"
if [ -n "${NOISE:-}" ]; then
  SNR="${NOISE_SNR:-10}"
  MIC="$TRACK/noisy-$NOISE-$SNR.wav"
  if [ ! -s "$MIC" ] || [ "$MIC" -ot "$TRACK/ref.wav" ]; then
    "$PY" -I "$SCRIPT_DIR/live-browser-noise.py" --track "$TRACK/ref.wav" --clips "$VB/assets/raw" \
      --type "$NOISE" --snr "$SNR" --out "$MIC"
  fi
  NAME="$PROFILE-$NOISE$SNR"
fi

n="${2:-}"
if [ -z "$n" ]; then
  n=1
  while [ -e "$VB/out/live-browser/$NAME-$n" ]; do n=$((n + 1)); done
fi
RUN="$VB/out/live-browser/$NAME-$n"
rm -rf "$RUN"
mkdir -p "$RUN/lane"
cp "$TRACK/ref.wav" "$RUN/ref.wav"
[ "$MIC" = "$TRACK/ref.wav" ] || cp "$MIC.json" "$RUN/lane/noise.json"

# alice holds push-to-talk 0.3 s past the file; each side's loop ends with the talk (bench
# mode), so DURATION is only the fallback
TALK_MS=$("$PY" -I -c 'import sys; print(int(float(sys.argv[1]) * 1000) + 300)' "$TRACK_S")
DURATION=$((TALK_MS + 30000))
APM_PARAM=""
[ "${BENCH_APM:-1}" = 0 ] && APM_PARAM="&bench_apm=0"
export CHROME TALK_MS DURATION APM_PARAM PORT MIC

echo "live-browser $NAME-$n: qdisc '$(qdisc_of "$PROFILE")', track ${TRACK_S} s, waiting for the heavy lock"
t0=$(date +%s)
status=0
flock "$MAIN/target/heavy.lock" unshare --user --map-root-user --net \
  bash "$0" --inner "$PROFILE" "$RUN" 2>&1 | tee "$RUN/lane/run.txt" || status=$?
t1=$(date +%s)
"$PY" -I "$SCRIPT_DIR/live-browser-post.py" --run "$RUN" --profile "$PROFILE" \
  --qdisc "$(qdisc_of "$PROFILE")" --track "$TRACK/track.json" --root "$ROOT" \
  --chrome "$("$CHROME" --version 2>/dev/null || echo unknown)" --lane-seconds $((t1 - t0)) \
  --apm "${BENCH_APM:-1}" $([ "${KEEP_RAW:-}" = 1 ] && echo --keep-raw) || status=$?
echo "live-browser $NAME-$n: lane $((t1 - t0)) s, exit $status -> $RUN"
exit "$status"
