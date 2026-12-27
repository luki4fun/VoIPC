#!/usr/bin/env bash
# Share bench, browser live lane (B2): glass to glass. alice shares a known scene from a
# headless Chromium, bob (and bob2, bob3) watch it from their own, over the real relay with real E2E,
# in a private network namespace (unshare --user --net, no sudo) with the profile's netem.
#
#   tools/share-bench/lane_browser.sh <profile> <scene> <run-dir>
#
# <scene> is a directory name under $ASSETS/scenes (e.g. code-scroll-1920x1080-30); its
# video.mkv is turned once into a lossless VP9 4:4:4 webm (prep_assets.sh), which alice's page
# plays and draws into the canvas her share captures (client/src/web/selftest-share-bench.ts).
# <scene> `none`: no share at all, only alice's camera (CAMERA=1) and her voice (score_camera.py).
#
# Profiles (netem on loopback, on the relay's port only: a prio qdisc and u32 filters send the
# relay's traffic, both ways, through one netem class; DevTools and the asset server stay
# unshaped). Loopback is one device, so alice->relay and relay->bob cross the same class:
# twice the delay, about twice the loss, and one shared rate, as CI's lanes.
#   clean    none
#   capped   rate 6mbit delay 20ms limit 100      (CI's capped lane)
#   lossy5   delay 40ms 20ms loss 5%              (CI's lossy lane)
#   jitter   delay 40ms 25ms
#   burst    clean, plus a 300 ms 100 % loss hole HOLE_AT s after bob's watch (default 12)
#   tcp      clean, the relay's UDP port dropped (iptables), so both fall back to TCP
#   tcpcap   capped's netem with tcp's dropped UDP: the TCP fallback on a capped link, where voice
#            and video share one socket (1.17, the camera's keyframes beside voice)
#   late     clean, bob watches 10 s after the share started
#   two      clean, and a second viewer bob2 whose own link is lossy5: he talks to the relay
#            at 127.0.0.3, and a filter on that address gives him his own netem class
#   twolossy two, and a third viewer bob3 on a lossy5 link too (127.0.0.4, bob2's netem class):
#            two lossy viewers and a clean one, what two bad links cost the share (P4a)
#   delay100 delay 100ms, nothing else (the skeptic's latency control: +200 ms glass to glass)
#   jitnr    delay 40ms 25ms rate 1gbit: jitter's delays without its reordering (with a rate netem
#            sends in order: each packet leaves no earlier than the one before it, as a real queue)
#   wifi-jitter  a healthy link's Wi-Fi: 26 ms round trip, and every 4-8 s 300-600 ms of 60 ms
#            more, in order (as jitnr), no loss, no cap; the same spikes at the same times every run
#   thin     26 ms round trip, and from bob's camera watch on 200 kbit/s (limit 40) on the relay's
#            way out only: a viewer whose link is too small for a camera's upper rungs, its
#            sender's own link untouched
#   bneck    delay 20ms, then a byte-limited bottleneck: tbf rate 6mbit burst 15000 limit 75000 (a
#            75,000-byte queue, 100 ms at 6 Mbit/s, counted in bytes, so a GSO batch is not one
#            "packet" as in capped's netem limit); lo's MTU is 1500 in this profile, as on a real path
#
# Environment:
#   SOUND      none | flash-beep | stereo-test | film   the display's audio track (default:
#              flash-beep for a flash-beep scene, else none). With a sound alice does not talk.
#   RES        share_res (480 | 720 | 1080, default 1080); the scene is scaled to fit, as
#              Chromium's display capture does
#   SECS       how long bob watches (default 25)
#   PROBE=0    bob reads no barcode (draw times only): what the probe costs in drawn fps
#   PIC_EVERY  keep every Nth captured and drawn frame as a PNG (picture runs; default 0)
#   TALK=0     alice does not talk (default: she talks, so bob's voice counters move)
#   PORT       relay port (default 19987; private namespace)
#   RELAY_BIN, DIST  the relay to run and the page it was built with (default: this tree's), so a
#              kept build is measured by the same lane
#   NO_LOCK=1  do not take the heavy lock (the caller holds it: quick.sh)
#   PACE=0|1   0: alice hands each frame over as her <video> presents it; 1: on the scene's clock
#              (default: the page's, paced below 50 fps; selftest-share-bench.ts says why)
# Negative controls (tools/share-bench/controls.py), off by default:
#   JUDDER_MS=13                every other frame handed over 13 ms later (intervals 20/46 at 30 fps)
#   STALL_AT_MS=12000 STALL_MS=500  alice's page stalls 500 ms, 12 s after her first frame
#   AV_OFFSET_MS=120            the scene's sound starts 120 ms late (a delayed copy of its WAV)
#   MONO=1                      stereo-test.wav downmixed to mono (both channels the same)
#
# Writes <run-dir>/: alice/ bob/ [bob2/ bob3/] (info.json, rec-*.f32, pics/), lane/ (SELFTEST lines,
# relay log, qdisc stats, events.json with the hole's times), run.json, then the scorers'
# timing.json and sound.json (score_timing.py, score_sound.py).
#
# Prerequisites: VOIPC_SELFTEST=1 npm run web in this worktree, chromium, node 22, ffmpeg,
# openssl, unshare, tc, iptables; the venv at $SQ/venv.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
SQ="${SHARE_Q_DIR:-$ROOT/target/share-q}"
ASSETS="${ASSETS:-$SQ/assets}"
BENCH_ASSETS="${BENCH_ASSETS:-$SQ/out/B2-assets}"
PY="${PY:-$SQ/venv/bin/python}"
LOCK="${LOCK:-$ROOT/target/heavy.lock}"
PORT="${PORT:-19987}"
RELAY_BIN="${RELAY_BIN:-$ROOT/target/release/voipc-server}"
DIST="${DIST:-$ROOT/client/dist-web}"
APORT=$((PORT + 1))

qdisc_of() {
  case "$1" in
    clean | tcp | late | two | twolossy) echo "" ;;
    capped | tcpcap) echo "rate 6mbit delay 20ms limit 100" ;;
    lossy5) echo "delay 40ms 20ms loss 5%" ;;
    jitter) echo "delay 40ms 25ms" ;;
    burst) echo "delay 0ms" ;;
    delay100) echo "delay 100ms" ;;
    jitnr) echo "delay 40ms 25ms rate 1gbit" ;;
    wifi-jitter) echo "delay 13ms rate 1gbit" ;;
    thin) echo "delay 26ms rate 1gbit" ;;
    bneck) echo "delay 20ms" ;;
    *) return 1 ;;
  esac
}

# A queue behind the profile's netem (netem's class 10:1), for the profiles that need one
child_of() {
  case "$1" in
    bneck) echo "tbf rate 6mbit burst 15000 limit 75000" ;;
    *) echo "" ;;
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
  ip addr add 127.0.0.3/8 dev lo 2>/dev/null || true
  ip addr add 127.0.0.4/8 dev lo 2>/dev/null || true
  # The viewers on a lossy link of their own, each at its address
  declare -A lossy_at=()
  case "$PROFILE" in
    two) lossy_at=([bob2]=127.0.0.3) ;;
    twolossy) lossy_at=([bob2]=127.0.0.3 [bob3]=127.0.0.4) ;;
  esac
  # The relay's traffic (its port, either way) through class 1:1; the lossy viewers' (bob2 at
  # 127.0.0.3, bob3 at 127.0.0.4) through 1:2
  tc qdisc add dev lo root handle 1: prio bands 3 priomap 2 2 2 2 2 2 2 2 2 2 2 2 2 2 2 2
  if [ -n "$QDISC" ]; then
    # shellcheck disable=SC2086
    tc qdisc add dev lo parent 1:1 handle 10: netem $QDISC
  fi
  CHILD="$(child_of "$PROFILE")"
  if [ -n "$CHILD" ]; then
    # A 64 KB loopback segment would never fit the bottleneck's burst: real packet sizes
    ip link set lo mtu 1500
    # shellcheck disable=SC2086
    tc qdisc add dev lo parent 10:1 handle 11: $CHILD
  fi
  if [ "${#lossy_at[@]}" -gt 0 ]; then
    tc qdisc add dev lo parent 1:2 handle 20: netem delay 40ms 20ms loss 5%
    for addr in "${lossy_at[@]}"; do
      tc filter add dev lo parent 1: protocol ip prio 1 u32 match ip dst "$addr/32" flowid 1:2
      tc filter add dev lo parent 1: protocol ip prio 1 u32 match ip src "$addr/32" flowid 1:2
    done
  fi
  [ "$PROFILE" = thin ] ||
    tc filter add dev lo parent 1: protocol ip prio 2 u32 match ip dport "$PORT" 0xffff flowid 1:1
  tc filter add dev lo parent 1: protocol ip prio 2 u32 match ip sport "$PORT" 0xffff flowid 1:1
  if [ "$PROFILE" = tcp ] || [ "$PROFILE" = tcpcap ]; then
    iptables -I INPUT -i lo -p udp --dport "$PORT" -j DROP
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
    -extfile <(printf "subjectAltName=DNS:localhost,IP:127.0.0.1,IP:127.0.0.3,IP:127.0.0.4\nextendedKeyUsage=serverAuth\nbasicConstraints=critical,CA:FALSE\n") 2>/dev/null
  cat "$WORK/leaf.crt" "$WORK/ca.crt" > "$WORK/server.crt"
  printf '[\n  { "name": "lobby-chat", "text": true, "auto_join": true }\n]\n' > "$WORK/channels.json"
  printf 'cert_path = "server.crt"\nkey_path = "server.key"\n' > "$WORK/server.toml"
  # The relay's defaults otherwise (group key on), with the TCP fallback as test-web.sh runs it.
  # Bound to every address of the namespace: bob2 reaches it at 127.0.0.3, bob3 at 127.0.0.4
  (cd "$WORK" && RUST_LOG="${RUST_LOG:-$RELAY_LOG}" exec "$RELAY_BIN" --config server.toml --host 0.0.0.0 \
    --tcp-port "$PORT" --udp-port "$PORT" --cert server.crt --key server.key --channels channels.json \
    --tcp-fallback > "$LANE/server.log" 2>&1) &
  pids+=($!)
  node "$SCRIPT_DIR/serve.mjs" "$BENCH_ASSETS" "$APORT" "$WORK/server.crt" "$WORK/server.key" > "$LANE/serve.log" 2>&1 &
  pids+=($!)
  for _ in $(seq 1 100); do
    curl -sk --http2-prior-knowledge "https://127.0.0.1:$PORT/wt.json" 2>/dev/null | grep -q '"hash"' && break
    sleep 0.2
  done
  curl -sk --http2-prior-knowledge "https://127.0.0.1:$PORT/wt.json" 2>/dev/null | grep -q '"hash"' ||
    { echo "relay did not come up"; cat "$LANE/server.log"; exit 1; }
  # The relay serves the bundle this worktree built (dev-run-quirks: a stale embed measures
  # old code)
  served=$(curl -sk "https://127.0.0.1:$PORT/" | grep -o 'assets/index-[A-Za-z0-9_-]*\.js' | head -1 || true)
  [ -n "$served" ] && [ -e "$DIST/$served" ] ||
    { echo "the relay serves $served, not the page in $DIST: npm run web again"; exit 1; }

  declare -A cdp
  boot() { # name port
    local name="$1" port="$2"
    "$CHROME" --headless=new --no-sandbox --disable-gpu --ignore-certificate-errors \
      --use-fake-ui-for-media-stream --use-fake-device-for-media-stream \
      --disable-audio-output --autoplay-policy=no-user-gesture-required \
      --enable-logging=stderr --v=0 --remote-debugging-port="$port" \
      --user-data-dir="$WORK/profile-$name" about:blank > /dev/null 2> "$WORK/$name.log" &
    pids+=($!)
    cdp[$name]=$port
  }
  viewers=(bob)
  [ "${#lossy_at[@]}" -gt 0 ] && viewers+=(bob2)
  [ "$PROFILE" = twolossy ] && viewers+=(bob3)
  boot alice 9241
  boot bob 9242
  [ -n "${lossy_at[bob2]:-}" ] && boot bob2 9243
  [ -n "${lossy_at[bob3]:-}" ] && boot bob3 9244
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
  ms() { date +%s%3N; }
  # What the page's console said of its camera: every level it took and why (score_camera.py)
  camera_lines() {
    grep -aE '"camera (level|paused|on)[^"]*"' "$WORK/$1.log" | sed 's/, source:.*$//' > "$LANE/$1-camera.txt" || true
  }
  open_page "${cdp[alice]}" "https://127.0.0.1:$PORT/?$ALICE_Q"
  wait_line "$WORK/alice.log" 'SELFTEST early-chat-sent' 90 ||
    { echo "alice never got into her channel"; grep -ao 'SELFTEST .*' "$WORK/alice.log" | tail -5; exit 1; }
  open_page "${cdp[bob]}" "https://127.0.0.1:$PORT/?$BOB_Q&name=bob"
  for v in bob2 bob3; do
    if [ -n "${lossy_at[$v]:-}" ]; then open_page "${cdp[$v]}" "https://${lossy_at[$v]}:$PORT/?$BOB_Q&name=$v"; fi
  done
  t_bob=$(date +%s.%N)
  ok=1
  events="{}"
  if [ "$PROFILE" = burst ]; then
    if wait_line "$WORK/bob.log" 'SELFTEST watch-requested' 90; then
      sleep "${HOLE_AT:-12}"
      h0=$(ms)
      tc qdisc change dev lo parent 1:1 handle 10: netem delay 0ms loss 100%
      h1=$(ms)
      sleep 0.3
      h2=$(ms)
      tc qdisc change dev lo parent 1:1 handle 10: netem delay 0ms
      h3=$(ms)
      events="{\"hole\":[$h0,$h1,$h2,$h3]}"
    else
      echo "bob never asked to watch"
    fi
  fi
  if [ "$PROFILE" = wifi-jitter ]; then
    (
      RANDOM=7
      while :; do
        sleep "$((4 + RANDOM % 5)).$((RANDOM % 10))"
        tc qdisc change dev lo parent 1:1 handle 10: netem delay 43ms rate 1gbit
        sleep "0.$((3 + RANDOM % 4))"
        tc qdisc change dev lo parent 1:1 handle 10: netem $QDISC
      done
    ) &
    pids+=($!)
  fi
  if [ "$PROFILE" = thin ]; then
    wait_line "$WORK/bob.log" 'SELFTEST camera-watch-requested' 90 || { echo "bob never watched"; ok=0; }
    tc qdisc change dev lo parent 1:1 handle 10: netem delay 26ms rate 200kbit limit 40
  fi
  if [ "$SCENE" = none ]; then
    for n in alice bob; do
      wait_line "$WORK/$n.log" 'SELFTEST done' $((DURATION / 1000 + 90)) || { echo "$n never finished"; ok=0; }
      grep -ao 'SELFTEST .*' "$WORK/$n.log" | sed 's/", source:.*$//' > "$LANE/$n.txt" || true
      camera_lines "$n"
    done
    [ "$ok" = 1 ]
    exit $?
  fi
  for v in "${viewers[@]}"; do
    wait_line "$WORK/$v.log" 'SELFTEST sharebench-ready' $((DURATION / 1000 + 60)) || { echo "$v never finished"; ok=0; }
  done
  wait_line "$WORK/alice.log" 'SELFTEST sharebench-ready' 60 || { echo "alice never finished"; ok=0; }
  t_done=$(date +%s.%N)
  # The measurement is over: the pulls go over an unshaped loopback
  tc -s qdisc show dev lo > "$LANE/qdisc-stats.txt" 2>&1 || true
  tc qdisc del dev lo root 2>/dev/null || true
  if [ "$PROFILE" = tcp ] || [ "$PROFILE" = tcpcap ]; then iptables -D INPUT -i lo -p udp --dport "$PORT" -j DROP; fi
  node "$SCRIPT_DIR/pull.mjs" "${cdp[alice]}" "$RUN/alice" || ok=0
  for v in "${viewers[@]}"; do node "$SCRIPT_DIR/pull.mjs" "${cdp[$v]}" "$RUN/$v" || ok=0; done
  # The pages' own wrap-up (stats, ladder, trace) comes after sharebench-ready
  for n in alice "${viewers[@]}"; do wait_line "$WORK/$n.log" 'SELFTEST done' 30 || true; done
  for n in alice "${viewers[@]}"; do
    grep -ao 'SELFTEST .*' "$WORK/$n.log" | sed 's/", source:.*$//' > "$LANE/$n.txt" || true
    camera_lines "$n"
    grep -aiE 'video|share|encode|decode|webcodecs|render' "$WORK/$n.log" | grep -av 'SELFTEST' | tail -60 > "$LANE/$n-browser.txt" || true
  done
  printf '{"t_start":%s,"t_bob":%s,"t_done":%s,"events":%s}\n' "$t_start" "$t_bob" "$t_done" "$events" > "$LANE/times.json"
  [ "$ok" = 1 ]
  exit $?
fi

# ── Outer part ─────────────────────────────────────────────────────────────────────────
PROFILE="${1:-}"
SCENE="${2:-}"
RUN="${3:-}"
if ! qdisc_of "$PROFILE" > /dev/null 2>&1 || [ -z "$SCENE" ] || [ -z "$RUN" ]; then
  sed -n '2,64p' "$0" | sed 's/^# \{0,1\}//'
  exit 2
fi
RUN="$(realpath -m "$RUN")"
CHROME="${CHROME:-$(command -v chromium || command -v chromium-browser || command -v google-chrome || true)}"
[ -n "$CHROME" ] || { echo "no chromium found (set CHROME=...)"; exit 1; }
[ -x "$RELAY_BIN" ] || { echo "no relay: VOIPC_SELFTEST=1 npm run web first"; exit 1; }
grep -qs sharebench "$DIST"/assets/*.js ||
  { echo "$DIST has no share bench: VOIPC_SELFTEST=1 npm run web"; exit 1; }
[ "$SCENE" = none ] || [ -d "$ASSETS/scenes/$SCENE" ] || { echo "no scene $ASSETS/scenes/$SCENE"; exit 1; }

# The scene's size and rate from its name: <name>-<W>x<H>-<fps>
read -r SW SH SFPS < <(echo "${SCENE/#none/none-0x0-30}" | sed -E 's/.*-([0-9]+)x([0-9]+)-([0-9]+)$/\1 \2 \3/')
SOUND="${SOUND:-$(case "$SCENE" in flash-beep-*) echo "flash-beep" ;; *) echo none ;; esac)}"
RES="${RES:-1080}"
SECS="${SECS:-25}"
TALK="${TALK:-$([ "$SOUND" = none ] && echo 1 || echo 0)}"
WATCH_DELAY=0
[ "$PROFILE" = late ] && WATCH_DELAY=10000

# Short paths for Chromium's sockets (dev-run-quirks: a long TMPDIR aborts it)
mkdir -p "$SQ/tmp/b2"
ln -sfn "$SQ/tmp/b2" /tmp/sq-b2
export TMPDIR=/tmp/sq-b2

[ "$SCENE" = none ] || "$SCRIPT_DIR/prep_assets.sh" "$SCENE" "$SOUND"
AUDIO_Q=""
AV_OFFSET_MS="${AV_OFFSET_MS:-0}"
MONO="${MONO:-0}"
FB_WAV="flash-beep-$SFPS.wav"
ST_WAV="stereo-test.wav"
# Controls: a delayed copy of the beeps (same length, so the loop stays with the picture), a
# mono copy of the stereo test
if [ "$AV_OFFSET_MS" != 0 ]; then
  FB_WAV="flash-beep-$SFPS-av$AV_OFFSET_MS.wav"
  [ -s "$BENCH_ASSETS/$FB_WAV" ] || ffmpeg -hide_banner -loglevel error -y -i "$BENCH_ASSETS/flash-beep-$SFPS.wav" \
    -af "adelay=$AV_OFFSET_MS:all=1" -t 20 -c:a pcm_s16le "$BENCH_ASSETS/$FB_WAV"
fi
if [ "$MONO" = 1 ]; then
  ST_WAV="stereo-test-mono.wav"
  [ -s "$BENCH_ASSETS/$ST_WAV" ] || ffmpeg -hide_banner -loglevel error -y -i "$BENCH_ASSETS/stereo-test.wav" \
    -af "pan=stereo|c0=0.5*c0+0.5*c1|c1=0.5*c0+0.5*c1" -c:a pcm_s16le "$BENCH_ASSETS/$ST_WAV"
fi
case "$SOUND" in
  none) ;;
  flash-beep) AUDIO_Q="&scene_audio=https://127.0.0.1:$((PORT + 1))/$FB_WAV" ;;
  stereo-test) AUDIO_Q="&scene_audio=https://127.0.0.1:$((PORT + 1))/$ST_WAV" ;;
  film) AUDIO_Q="&scene_audio=https://127.0.0.1:$((PORT + 1))/film.wav" ;;
  *) echo "unknown SOUND $SOUND"; exit 2 ;;
esac

rm -rf "$RUN"
mkdir -p "$RUN/lane"
# bob's main loop: his start to the share's (about 9 s), the late delay, then SECS watching.
# alice outlasts him (her clock starts 4 s after his seat), and talks from 5 s in to the end
DURATION=$((10000 + WATCH_DELAY + SECS * 1000))
TALK_MS=$((DURATION - 7000))
FPS_Q="share_fps=$SFPS"
SCENE_Q="sharebench=1&scene=https://127.0.0.1:$((PORT + 1))/$SCENE.webm&scene_w=$SW&scene_h=$SH&scene_fps=$SFPS&share_res=$RES&$FPS_Q"
PIC_Q=""
[ "${PIC_EVERY:-0}" != 0 ] && PIC_Q="&pic_every=$PIC_EVERY&pic_max=${PIC_MAX:-40}"
CTL_Q=""
[ -n "${PACE:-}" ] && CTL_Q+="&pace=$PACE"
[ "${JUDDER_MS:-0}" != 0 ] && CTL_Q+="&judder_ms=$JUDDER_MS"
[ "${STALL_MS:-0}" != 0 ] && CTL_Q+="&stall_ms=$STALL_MS&stall_at_ms=${STALL_AT_MS:-12000}"
ALICE_Q="selftest=1&$SCENE_Q$AUDIO_Q$PIC_Q$CTL_Q&channel=bench&name=alice&role=talker&share=1&trace=1&duration=$((DURATION + 5000))&talk_ms=$TALK_MS$([ "$TALK" = 0 ] && echo '&talk=0' || true)"
BOB_Q="selftest=1&$SCENE_Q$PIC_Q&channel=bench&role=listener&watch=1&trace=1&duration=$DURATION&watch_delay_ms=$WATCH_DELAY$([ "${PROBE:-1}" = 0 ] && echo '&probe=0' || true)"
# CAMERA=1 (1.17): alice's camera on beside her share for the whole run (Chromium's fake device),
# bob watching it, so a row reads against the same row without it (camera brief rule 6)
if [ "$SCENE" = none ]; then
  CAMERA=1
  ALICE_Q="selftest=1&channel=bench&name=alice&role=talker&trace=1&duration=$DURATION&talk_ms=$TALK_MS"
  BOB_Q="selftest=1&channel=bench&role=listener&trace=1&duration=$((DURATION + 5000))"
fi
# Each camera frame the relay refuses is a debug line of its link's
RELAY_LOG=info
if [ "${CAMERA:-0}" = 1 ]; then
  RELAY_LOG=info,voipc_server::video_link=debug
  ALICE_Q+="&camera=1&camera_secs=600"
  BOB_Q+="&watch_camera=1"
fi
export CHROME PORT DURATION ALICE_Q BOB_Q BENCH_ASSETS HOLE_AT SCENE RELAY_BIN DIST RELAY_LOG
cat > "$RUN/run.json" <<JSON
{"profile":"$PROFILE","qdisc":"$(qdisc_of "$PROFILE")","queue":"$(child_of "$PROFILE")","scene":"$SCENE","scene_w":$SW,"scene_h":$SH,"scene_fps":$SFPS,
 "sound":"$SOUND","res":$RES,"secs":$SECS,"probe":${PROBE:-1},"pic_every":${PIC_EVERY:-0},"talk":$TALK,
 "watch_delay_ms":$WATCH_DELAY,"duration_ms":$DURATION,"pace":"${PACE:-auto}","judder_ms":${JUDDER_MS:-0},
 "camera":${CAMERA:-0},"stall_ms":${STALL_MS:-0},"stall_at_ms":${STALL_AT_MS:-12000},"av_offset_ms":$AV_OFFSET_MS,"mono":$MONO,"chrome":"$("$CHROME" --version 2>/dev/null || echo unknown)",
 "commit":"$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)","dirty_files":$(git -C "$ROOT" status --porcelain 2>/dev/null | wc -l)}
JSON

echo "share lane $PROFILE $SCENE sound=$SOUND res=$RES: about $(((DURATION + 30000) / 1000)) s -> $RUN"
t0=$(date +%s)
status=0
inner=(unshare --user --map-root-user --net bash "$0" --inner "$PROFILE" "$RUN")
if [ "${NO_LOCK:-}" = 1 ]; then
  "${inner[@]}" 2>&1 | tee "$RUN/lane/run.txt" || status=$?
else
  flock "$LOCK" "${inner[@]}" 2>&1 | tee "$RUN/lane/run.txt" || status=$?
fi
t1=$(date +%s)
[ "$SCENE" = none ] || "$PY" -I "$SCRIPT_DIR/score_timing.py" "$RUN" || status=$?
if [ "${CAMERA:-0}" = 1 ]; then "$PY" -I "$SCRIPT_DIR/score_camera.py" "$RUN" || status=$?; fi
if [ "$SOUND" != none ]; then "$PY" -I "$SCRIPT_DIR/score_sound.py" "$RUN" || status=$?; fi
if [ "${PIC_EVERY:-0}" != 0 ]; then "$PY" -I "$SCRIPT_DIR/score_live_picture.py" "$RUN" || status=$?; fi
echo "share lane $PROFILE $SCENE: $((t1 - t0)) s, exit $status"
exit "$status"
