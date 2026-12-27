#!/usr/bin/env bash
# End-to-end smoke test of the web client: starts a server with the embedded web
# client on test ports, runs two headless browsers (fake microphone) through the
# in-page self-test (?selftest=1), and checks that they see each other, exchange
# the media key, hear voice, and read each other's E2E chat.
#
# BROWSER=chromium (default) or BROWSER=firefox picks the engine. BROWSER_ALICE
# and BROWSER_BOB override it per side, which is how the mixed lane runs a
# Chromium sharer (H.264) against a Firefox viewer and the other way round.
#
# TRANSPORT=quic (default) or TRANSPORT=tcp picks how the browsers connect, and
# TRANSPORT_ALICE / TRANSPORT_BOB override it per side: tcp skips WebTransport
# (?transport=tcp) and runs the session through the server's TCP fallback, so
# every check below then proves the tunnel carries what QUIC does — and a mixed
# run, that the relay is the same across the two.
#
# SHARE_RES (480, 720, 1080), SHARE_FPS (15, 30, 60) and SHARE_NOISE (random blocks a
# frame, so the encoder needs its bitrate) set what alice's share sends (default 480p at
# 15 fps, no noise). EXPECT_LADDER=1 is the capped-link lane (CI rates loopback):
# bob's voice loses at most 2 %, his canvas gets pictures in every 10 s window, and
# alice's quality ladder (its changes, as her sharer logs them) steps down at least once;
# and bob's picture neither freezes nor lags far past what 1.16 does there
# (tools/lane-share-view.mjs: its limits and where they come from).
# Voice is counted over the first 4 s alice talks once video flows (the lane's own bar,
# as it was measured over a 4 s talk), and over the 4 s after a climb, if one came while
# she talked (shown, not gated). Give it DURATION=45000, and TALK_MS (how long alice
# talks, default 4000) long enough that her voice crosses the share's start and its climb.
#
# EXPECT_FALLBACK=1 is for a run with the relay's UDP ports blocked (the CI
# lane drops them with iptables): both browsers ask for QUIC as usual, and
# both must have raced over to the TCP fallback on their own.
#
# EDGE=1 puts a media edge between alice's share and bob (protocol 26): the relay lists
# edge e1 in its [pool] with local_first = 0, one `voipc-server -c edge.toml edge` links to
# it, and bob, the share's first viewer, is sent there. He must report the edge ready, never
# failed, and decode alice's frames, which then came through the edge.
#
# CAMERA=1 is the camera lane (1.17, selftest-camera.ts): alice turns her camera on with
# Chromium's fake device (its preview first, then "Turn on") beside her share, bob watches it
# 3 s later on a canvas of his own. Her camera must send nothing before he watches, then frames
# he draws; its device must be closed after she turns it off, after she turns it on again and
# moves to a room of her own at the end, and after she turns it on there and leaves voice.
#
# The relays run with the group key on (group_key's default): text channels and voice
# rooms take their keys from it, and the run checks a text post and a voice join under it.
# With alice in Chromium her page is hidden (DevTools: a blank tab of her own browser in
# front of it) from before bob comes until he has read her in the text channel: she made the
# voice room and the text channel, so she holds their keys, as a browser hidden or in a call
# does when nobody else can, and both of bob's joins must land. Whether her timers were clamped
# meanwhile is said (in a call they are not), and who held the keys.
# GK=0 runs the relays with the key off (group_key = false): the old paths, still tested.
#
# UI_TEST=0 skips test-ui.mjs. It drives its own Chromium and reads none of the
# settings above, so CI runs it only where the network differs. UI_LANES="ui" (names
# from add_lane below, space-separated) runs only those of the browser lanes, for a
# change that touches one of them; unset runs them all.
#
# FILE_KIB (default 10240) is the file alice sends bob while she talks, which
# bob fetches and checks byte for byte; FILE_KIB=0 sends none, for comparing
# voice with and without a transfer.
#
# SIDE_BY_SIDE=1 runs test-ui.mjs and the other browser lanes at the same time,
# SIDE_BY_SIDE=0 one after another. Unset, it is 1 with 8 or more cores (nproc):
# each lane brings its own relay and browsers. CI sets it itself on its 4 cores.
#
# Prerequisites: VOIPC_SELFTEST=1 npm run web (a release bundle has no self-test),
# cargo build --release --locked -p voipc-server --example import_replay (the move
# lane's importer; not with UI_TEST=0), openssl, curl with HTTP/2, and either
# chromium (CHROME=/path/to/chrome) or,
# for the Firefox lane, firefox (FIREFOX=...) plus certutil to trust the test
# certificate (Arch: nss, Debian/Ubuntu: libnss3-tools).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$SCRIPT_DIR"

# Reading a job's log needs admin rights on the repository, its annotations
# need none: so under GitHub Actions every red exit leaves one, readable from
# /repos/:owner/:repo/check-runs/:id/annotations without a token. die() for the
# planned exits; the EXIT trap names the command for any other (set -e).
annotated=0
annotate() { # title detail
  annotated=1
  [ -n "${GITHUB_ACTIONS:-}" ] || return 0
  printf '::error title=%s::%s\n' "$1" \
    "$(printf '%s\n' "${2:0:3000}" | sed 's/\x1b\[[0-9;]*m//g' |
      awk '{ gsub(/%/, "%25"); gsub(/\r/, "%0D"); printf "%s%%0A", $0 }')"
}
die() { echo "$*" >&2; annotate "test-web" "$*"; exit 1; }
failed_at=""
lanes_running=()
# UDP packets the kernel dropped for a full socket buffer, machine-wide. A relay's socket
# overflowing is silent, and what it looks like is a connection that fails under load.
udp_drops() { awk '/^Udp:/ { if (!c) { for (i = 1; i <= NF; i++) if ($i == "RcvbufErrors") c = i } else print $c }' /proc/net/snmp 2>/dev/null || echo 0; }
udp_drops_before=$(udp_drops)
# `wait` before rm: Chromium is still writing its profile when SIGTERM lands,
# and under `set -e` a failing rm inside the trap would turn a green run red.
# (Run by the EXIT trap; $(jobs -p) splits into pids on purpose.)
# shellcheck disable=SC2329,SC2046
on_exit() {
  local status=$?
  kill $(jobs -p) 2>/dev/null || true
  wait 2>/dev/null || true
  # Side by side a lane's output waits for its end: killed first (a CI step's
  # timeout), this is the only place a hang can be read from.
  for lane in "${lanes_running[@]}"; do
    echo "--- $lane did not finish; its output so far:"
    cat "$WORK/$lane.txt" 2>/dev/null || true
  done
  if [ "$status" -ne 0 ] && [ "$annotated" = 0 ]; then
    echo "test-web: exit $status${failed_at:+ at line $failed_at}" >&2
    annotate "test-web ${BROWSER_ALICE:-} -> ${BROWSER_BOB:-}" "$(
      echo "exit $status${failed_at:+ at line $failed_at}"
      for f in fails.txt ui.txt server.log; do
        if [ -n "${WORK:-}" ] && [ -s "$WORK/$f" ]; then echo "--- $f"; tail -n 15 "$WORK/$f"; fi
      done)" || true
  fi
  # KEEP_LOGS=<dir>: every lane's output and relay log copied there first, for a CI job to
  # upload (the soak workflow, and any red browser job)
  # A directory per run: a CI job runs this several times, and the names repeat.
  if [ -n "${KEEP_LOGS:-}" ] && [ -n "${WORK:-}" ]; then
    local kept
    kept="$KEEP_LOGS/test-web-$(date +%H%M%S)-$$"
    mkdir -p "$kept" 2>/dev/null &&
      find "$WORK" -maxdepth 1 -type f \( -name '*.txt' -o -name '*.log' \) -exec cp {} "$kept/" \; 2>/dev/null || true
    # The UI browsers' network logs, only when the UI lane failed: soak 45269825608 lost a wasm
    # body there ("Response body loading was aborted") and only a NetLog names why
    if grep -qs "FAIL the UI regression test" "$WORK/fails.txt"; then
      for f in "$WORK"/ui-netlog-*.json; do
        [ -s "$f" ] && gzip -c "$f" > "$kept/$(basename "$f").gz" 2>/dev/null || true
      done
    fi
  fi
  if [ -n "${WORK:-}" ]; then rm -rf "$WORK" 2>/dev/null || true; fi
}
set -E
trap 'failed_at="$LINENO: $BASH_COMMAND"' ERR
trap on_exit EXIT

BROWSER="${BROWSER:-chromium}"
BROWSER_ALICE="${BROWSER_ALICE:-$BROWSER}"
BROWSER_BOB="${BROWSER_BOB:-$BROWSER}"
for b in "$BROWSER_ALICE" "$BROWSER_BOB"; do
  case "$b" in
    chromium)
      CHROME="${CHROME:-$(command -v chromium || command -v chromium-browser || command -v google-chrome || true)}"
      [ -n "$CHROME" ] || die "no chromium found (set CHROME=...)"
      ;;
    firefox)
      FIREFOX="${FIREFOX:-$(command -v firefox || true)}"
      [ -n "$FIREFOX" ] || die "no firefox found (set FIREFOX=...)"
      command -v certutil >/dev/null || die "certutil missing (Arch: nss, Debian: libnss3-tools)"
      # Chrome falls back to a fake audio device; Firefox does not. With no
      # sound server its AudioContext never starts, so it captures nothing and
      # plays nothing, and the two voice checks fail with played:0 on both
      # sides for reasons the log never names. A null sink is enough.
      if command -v pactl >/dev/null 2>&1 && ! pactl info >/dev/null 2>&1; then
        echo "warning: no PulseAudio server — expect the Firefox voice checks to fail" >&2
        echo "         (start one with: pulseaudio --start --exit-idle-time=-1)" >&2
      fi
      ;;
    *) die "unknown browser '$b' (chromium or firefox)" ;;
  esac
done
TRANSPORT="${TRANSPORT:-quic}"
TRANSPORT_ALICE="${TRANSPORT_ALICE:-$TRANSPORT}"
TRANSPORT_BOB="${TRANSPORT_BOB:-$TRANSPORT}"
for t in "$TRANSPORT_ALICE" "$TRANSPORT_BOB"; do
  case "$t" in
    quic | tcp) ;;
    *) die "unknown transport '$t' (quic or tcp)" ;;
  esac
done
GK="${GK:-1}"
case "$GK" in
  0 | 1) ;;
  *) die "unknown GK '$GK' (1, the group key on, or 0, off)" ;;
esac
# The query parameter that puts a side on the TCP fallback
via() { [ "$1" = tcp ] && echo "&transport=tcp" || true; }
echo "browsers: alice=$BROWSER_ALICE over $TRANSPORT_ALICE, bob=$BROWSER_BOB over $TRANSPORT_BOB; group key $([ "$GK" = 0 ] && echo off || echo on)"
SERVER="${SERVER:-target/release/voipc-server}"
[ -x "$SERVER" ] || die "$SERVER missing — run VOIPC_SELFTEST=1 npm run web first"
grep -qs SELFTEST client/dist-web/assets/*.js ||
  die "client/dist-web has no self-test — rebuild with VOIPC_SELFTEST=1 npm run web"
[ "${UI_TEST:-1}" = 0 ] || [ -x target/release/examples/import_replay ] ||
  die "import_replay missing — cargo build --release --locked -p voipc-server --example import_replay"

TCP_PORT="${TCP_PORT:-19987}"
DURATION="${DURATION:-15000}"
SHARE_PARAMS="&share_res=${SHARE_RES:-480}&share_fps=${SHARE_FPS:-15}&share_noise=${SHARE_NOISE:-0}"
# The capped-link lane also prints what its share and voice did on the way (share-trace.ts)
if [ "${EXPECT_LADDER:-}" = 1 ]; then SHARE_PARAMS="$SHARE_PARAMS&trace=1"; fi
# The camera lane: alice sends a camera, bob watches it
CAMERA_ALICE=""; CAMERA_BOB=""
if [ "${CAMERA:-}" = 1 ]; then CAMERA_ALICE="&camera=1"; CAMERA_BOB="&watch_camera=1"; fi
# alice sends bob a file this size (KiB) while she talks; 0 sends none
FILE_KIB="${FILE_KIB:-10240}"
WORK="$(mktemp -d)"

# A Chromium side starts here, on a blank page, and is handed its self-test page through
# DevTools when its turn comes (run_browser). A page a browser loads in its first second can
# lose its files: Chrome changes its certificate verifier once just after it starts, and a load
# still being verified fails (net::ERR_CERT_VERIFIER_CHANGED, 0.4 s in, CI runs 43121449320,
# 43247162522, 43582560287). Loaded from the command line, the page was always in that second;
# bob's blank page then cost the 45 s below, and alice's 15 s had gone by (soak 43620651318).
# Now alice's page comes once the relays are up, and bob's after her first message (2 s and
# more on CI); a blank page of hers is still tried again, which bob waits for.
declare -A chrome_cdp chrome_pid
selftest_cdp=9221
boot_chrome() { # name logfile [profile-suffix]
  local cdp=$((selftest_cdp++))
  "$CHROME" --headless=new --no-sandbox --disable-gpu --ignore-certificate-errors \
    --use-fake-ui-for-media-stream --use-fake-device-for-media-stream \
    --autoplay-policy=no-user-gesture-required --enable-logging=stderr --v=0 \
    --remote-debugging-port="$cdp" --user-data-dir="$WORK/profile-$1${3:-}" \
    about:blank > /dev/null 2> "$2" &
  chrome_pid[$1]=$!
  chrome_cdp[$1]=$cdp
}
# The page into the browser's own tab, once its DevTools answer (node 22 has WebSocket)
open_in_chrome() { # cdp-port url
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
  ' "$1" "$2" || echo "warning: the browser on $1 did not take its page"
}
# A page hidden and shown again, as a tab behind another is: through DevTools a blank tab
# opens in front of it (hide), and goes again with the page brought back to the front (show)
page_cover() { # cdp-port hide|show
  node --input-type=module -e '
    const [port, what] = process.argv.slice(1);
    const at = `http://127.0.0.1:${port}/json`;
    const tabs = await (await fetch(`${at}/list`)).json();
    if (what === "hide") {
      await fetch(`${at}/new?about:blank`, { method: "PUT" });
    } else {
      for (const t of tabs) if (t.type === "page" && t.url === "about:blank") await fetch(`${at}/close/${t.id}`);
      const page = tabs.find((t) => t.type === "page" && t.url.includes("selftest=1"));
      if (page) await fetch(`${at}/activate/${page.id}`);
    }
  ' "$1" "$2" || echo "warning: the browser on $1 did not $2 the page"
}
[ "$BROWSER_ALICE" = firefox ] || boot_chrome alice "$WORK/alice.log"
[ "$BROWSER_BOB" = firefox ] || boot_chrome bob "$WORK/bob.log"

# A throwaway CA signs the page certificate. Chromium would take a self-signed
# one (it is started with --ignore-certificate-errors), but Firefox only trusts
# an imported *CA*: NSS ignores the "trusted peer" flag for server certificates,
# so a self-signed page cert ends at the interstitial and the test never runs.
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \
  -keyout "$WORK/ca.key" -out "$WORK/ca.crt" -days 2 -nodes \
  -subj "/CN=voipc-test-ca" -addext "basicConstraints=critical,CA:TRUE" \
  -addext "keyUsage=critical,keyCertSign" 2>/dev/null
openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \
  -keyout "$WORK/server.key" -out "$WORK/server.csr" -nodes \
  -subj "/CN=voipc-test" 2>/dev/null
openssl x509 -req -in "$WORK/server.csr" -CA "$WORK/ca.crt" -CAkey "$WORK/ca.key" \
  -CAcreateserial -out "$WORK/leaf.crt" -days 2 \
  -extfile <(printf "subjectAltName=DNS:localhost,IP:127.0.0.1\nextendedKeyUsage=serverAuth\nbasicConstraints=critical,CA:FALSE\n") 2>/dev/null
cat "$WORK/leaf.crt" "$WORK/ca.crt" > "$WORK/server.crt"

# One persistent channel, so the run covers what a server asks every client
# into: a text channel with auto_join. The join used to be fired from the
# channel list, which arrives while the client is still connecting, and the
# command refused it — with no channels.json, nothing here noticed.
cat > "$WORK/channels.json" <<'CHANNELS'
[
  { "name": "lobby-chat", "description": "Text channel everyone lands in", "text": true, "auto_join": true }
]
CHANNELS

# exec: the job pid must be the server itself, or the EXIT trap kills only the
# subshell and the server survives on the test ports
# --tcp-fallback on both servers, whatever the transport: the QUIC runs then
# also prove that offering the tunnel's http/1.1 leaves the h2 page alone.
# Files leave the relay a minute after their last use, so test-ui.mjs can see
# a member send one again, and nobody be able to
cat > "$WORK/server.toml" <<'TOML'
cert_path = "server.crt"
key_path = "server.key"
[files]
cache_mins = 1
TOML
# GK=0: the group key off, a top-level key, so before any table
if [ "$GK" = 0 ]; then sed -i '1i group_key = false' "$WORK/server.toml"; fi
# EDGE=1: edge e1 may link, and takes a share's viewers from the first on
EDGE_PORT=$((TCP_PORT + 3))
EDGE_SECRET="e2e-edge-secret-of-at-least-32-chars"
if [ "${EDGE:-}" = 1 ]; then
  printf '[pool]\nedges = { e1 = "%s" }\nlocal_first = 0\n' "$EDGE_SECRET" >> "$WORK/server.toml"
fi
(cd "$WORK" && exec "$SCRIPT_DIR/$SERVER" --config server.toml --host 127.0.0.1 --tcp-port "$TCP_PORT" --udp-port "$TCP_PORT" \
  --cert server.crt --key server.key --admin-token e2e-admin-token-0001 --channels channels.json --tcp-fallback \
  > "$WORK/server.log" 2>&1) &

for _ in $(seq 1 50); do
  curl -sk --http2-prior-knowledge "https://127.0.0.1:$TCP_PORT/wt.json" > "$WORK/wt.json" 2>/dev/null && break
  sleep 0.2
done
grep -q '"hash"' "$WORK/wt.json" || die "server did not come up: $(cat "$WORK/server.log")"
echo "server up: $(cat "$WORK/wt.json")"

# The edge pins the relay's certificate by what `cert fingerprint` prints, as OPERATING
# tells an operator to: the relay is an IP here, which no public certificate names.
# -c before the command: it is not a global argument.
if [ "${EDGE:-}" = 1 ]; then
  mkdir -p "$WORK/edge"
  fingerprint=$(cd "$WORK" && "$SCRIPT_DIR/$SERVER" -c server.toml cert fingerprint)
  cat > "$WORK/edge/edge.toml" <<TOML
core = "127.0.0.1:$TCP_PORT"
core_fingerprint = "$fingerprint"
name = "e1"
secret = "$EDGE_SECRET"
host = "127.0.0.1"
udp_port = $EDGE_PORT
public = "127.0.0.1:$EDGE_PORT"
TOML
  (cd "$WORK/edge" && exec "$SCRIPT_DIR/$SERVER" -c edge.toml edge > "$WORK/edge.log" 2>&1) &
  for _ in $(seq 1 100); do
    grep -q 'edge e1 linked from' "$WORK/server.log" && break
    sleep 0.2
  done
  grep -q 'edge e1 linked from' "$WORK/server.log" ||
    die "the edge did not link: $(cat "$WORK/edge.log")"
  echo "edge up: $(grep -o 'edge e1 linked from.*' "$WORK/server.log")"
fi

# A second, empty server for test-ui.mjs's multi-server lane: one client holding
# two connections at once is the thing to prove, and two ports on one host are
# two servers as far as the client can tell. Its own directory, because a server
# keeps its state next to where it runs. The certificate's SAN covers it too.
TCP_PORT2=$((TCP_PORT + 1))
mkdir -p "$WORK/s2"
cp "$WORK/server.crt" "$WORK/server.key" "$WORK/s2/"
printf 'cert_path = "server.crt"\nkey_path = "server.key"\n' > "$WORK/s2/server.toml"
if [ "$GK" = 0 ]; then sed -i '1i group_key = false' "$WORK/s2/server.toml"; fi
(cd "$WORK/s2" && exec "$SCRIPT_DIR/$SERVER" --config server.toml --host 127.0.0.1 --tcp-port "$TCP_PORT2" --udp-port "$TCP_PORT2" \
  --cert server.crt --key server.key --tcp-fallback > "$WORK/server2.log" 2>&1) &
for _ in $(seq 1 50); do
  curl -sk --http2-prior-knowledge "https://127.0.0.1:$TCP_PORT2/wt.json" 2>/dev/null | grep -q '"hash"' && break
  sleep 0.2
done

# A third server with accounts and open sign-up, for test-ui.mjs's accounts
# lane: a SQLite database and a key file of its own, both made at first start.
TCP_PORT3=$((TCP_PORT + 2))
mkdir -p "$WORK/s3"
cp "$WORK/server.crt" "$WORK/server.key" "$WORK/s3/"
cat > "$WORK/s3/server.toml" <<TOML
cert_path = "server.crt"
key_path = "server.key"
[accounts]
mode = "optional"
registration = "open"
TOML
if [ "$GK" = 0 ]; then sed -i '1i group_key = false' "$WORK/s3/server.toml"; fi
# One persistent text channel everyone lands in: its log is what the accounts
# lane reads back after its writer's reader was away.
cat > "$WORK/s3/channels.json" <<'CHANNELS'
[{ "name": "kept", "text": true, "auto_join": true }]
CHANNELS
(cd "$WORK/s3" && exec "$SCRIPT_DIR/$SERVER" --config server.toml --host 127.0.0.1 --tcp-port "$TCP_PORT3" \
  --udp-port "$TCP_PORT3" --admin-token e2e-admin-token-0001 > "$WORK/server3.log" 2>&1) &
for _ in $(seq 1 50); do
  curl -sk --http2-prior-knowledge "https://127.0.0.1:$TCP_PORT3/wt.json" 2>/dev/null | grep -q '"hash"' && break
  sleep 0.2
done

run_browser() { # name role extra-params logfile browser [profile-suffix]
  local url="https://127.0.0.1:$TCP_PORT/?selftest=1&name=$1&role=$2&duration=$DURATION$3"
  local engine="${5:-$BROWSER}"
  if [ "$engine" = firefox ]; then
    # Firefox has no --ignore-certificate-errors: the test CA goes into the
    # profile's own NSS database. console.log goes to stdout here (Chromium
    # logs it to stderr), so both streams land in the log file.
    local profile="$WORK/profile-$1${6:-}"
    mkdir -p "$profile"
    cat > "$profile/user.js" <<EOF
user_pref("media.navigator.streams.fake", true);
user_pref("media.navigator.permission.disabled", true);
user_pref("media.autoplay.default", 0);
user_pref("media.autoplay.blocking_policy", 0);
user_pref("devtools.console.stdout.content", true);
EOF
    certutil -A -n voipc-test-ca -t "C,," -i "$WORK/ca.crt" -d "sql:$profile"
    "$FIREFOX" -headless -no-remote -profile "$profile" "$url" > "$4" 2>&1 &
  else
    # Started at the top; a second go (a profile suffix) starts one of its own
    if [ -n "${6:-}" ] || [ -z "${chrome_cdp[$1]:-}" ]; then boot_chrome "$1" "$4" "${6:-}"; fi
    open_in_chrome "${chrome_cdp[$1]}" "$url"
    browser_pid=${chrome_pid[$1]}
    return
  fi
  browser_pid=$!
}

# A self-test page writes a line of its own (the app's version, then SELFTEST lines) within a
# second or two of its browser's start. One that writes nothing for LOAD_WAIT s stayed blank, as
# a first load now and then does on CI (run 43121449320: alice's Chromium ran for 90 s, her page
# never ran a line and the relay never saw her). Why is not known yet, so it says what it can:
# what the relay serves for the page right then, and the browser's last lines, in a NOTE; that
# browser goes (its log kept as <name>-blank.log) and one more starts with a fresh profile. The
# lanes on test-cdp.mjs do the same (`loadPage` with `retry`). The count is in the verdict.
LOAD_WAIT=45
blank_loads=0
page_up() { grep -qaE 'VoIPC [0-9]|SELFTEST ' "$1" 2>/dev/null; }
start_page() { # as run_browser
  run_browser "$@"
  local pid=$browser_pid
  for _ in $(seq 1 $((LOAD_WAIT * 10))); do
    page_up "$4" && return 0
    sleep 0.1
  done
  page_up "$4" && return 0
  blank_loads=$((blank_loads + 1))
  {
    echo "NOTE a first page load stayed blank and is tried again: $1, browser $(kill -0 "$pid" 2>/dev/null && echo running || echo gone)"
    echo "  the relay's page now: $(curl -sk -o /dev/null -w '%{http_code}, %{size_download} bytes in %{time_total} s' "https://127.0.0.1:$TCP_PORT/" 2>&1 || echo 'no answer')"
    echo "  the browser's last lines:"
    grep -av 'dbus' "$4" | tail -5 | sed 's/^/    /'
  } | tee -a "$WORK/notes.txt"
  kill "$pid" 2>/dev/null || true
  mv "$4" "${4%.log}-blank.log"
  run_browser "$@" -again
}

# alice creates the channel, becomes admin at the end and kicks bob; bob joins
# through an invite-link fragment (#channel=…) and expects the kick
# alice also shares her (synthetic) screen; bob watches it
start_page alice talker "&channel=e2e&textchannel=e2e-text&dm=bob&admin=e2e-admin-token-0001&kick=bob&share=1$SHARE_PARAMS&proximity=2d&pos=3,0,0&spatialtest=3d&file=$FILE_KIB&talk_ms=${TALK_MS:-4000}$CAMERA_ALICE$(via "$TRANSPORT_ALICE")" \
  "$WORK/alice.log" "$BROWSER_ALICE"
# Not a fixed stagger: the run asserts that a message alice sent *before* bob
# arrived reaches him as channel history, so the harness has to make "before"
# true. `sleep 1` did not. On a cold CI runner alice's browser is the first
# Chromium to start and pays for it, while bob's, launched a second later, finds
# the binary in the page cache and can reach create_channel first — then bob owns
# the channel, alice is the late joiner who gets the empty history, and the only
# check that fails is the one that names neither cause ("bob joined via the
# invite link" passes on a channel he created himself).
# alice logs early-chat-sent once her message is in her own history, and only after her text
# channel and its first line (made after it, on her hidden page, they once took 18 s; and her
# schedule then runs from 4 s after bob is seated, so a late bob meets all of it: selftest.ts). With
# UDP blocked she gives up on QUIC first, which took a cold runner over 30 s.
for _ in $(seq 1 900); do
  if grep -q 'SELFTEST early-chat-sent' "$WORK/alice.log"; then break; fi
  sleep 0.1
done
grep -q 'SELFTEST early-chat-sent' "$WORK/alice.log" ||
  echo "warning: alice never reported her first message — bob starts anyway, expect a history failure"
# The group key on and alice in Chromium: her page hidden before bob comes (the header).
# Not in the capped-link lane, which measures what her share sends.
hide_alice=0
if [ "$GK" = 1 ] && [ "$BROWSER_ALICE" = chromium ] && [ "${EXPECT_LADDER:-}" != 1 ]; then
  hide_alice=1
  page_cover "${chrome_cdp[alice]}" hide
  for _ in $(seq 1 300); do
    grep -qa 'SELFTEST page-visibility.*hidden' "$WORK/alice.log" && break
    sleep 0.1
  done
  grep -qa 'SELFTEST page-visibility.*hidden' "$WORK/alice.log" ||
    echo "warning: alice's page never said it was hidden — bob starts anyway"
fi
start_page bob listener "&textchannel=e2e-text&dm=alice&expect_kick=1$([ "$FILE_KIB" != 0 ] && printf '&expect_file=1')&watch=1$SHARE_PARAMS&pos=-3,0,0$CAMERA_BOB$(via "$TRANSPORT_BOB")#channel=e2e" \
  "$WORK/bob.log" "$BROWSER_BOB"

deadline=$(( $(date +%s) + DURATION / 1000 + 30 ))
# Her page comes back once bob holds the voice room's keys and has read her in the text
# channel: both of his joins landed while it was hidden. Or once his run is over.
joined_hidden=0
if [ "$hide_alice" = 1 ]; then
  until grep -qa 'media-key-installed' "$WORK/bob.log" &&
    grep -qa 'event channel-chat-message.*text hello from alice' "$WORK/bob.log"; do
    if grep -qa 'SELFTEST done' "$WORK/bob.log" || [ "$(date +%s)" -ge "$deadline" ]; then break; fi
    sleep 0.2
  done
  if grep -qa 'media-key-installed' "$WORK/bob.log" &&
    grep -qa 'event channel-chat-message.*text hello from alice' "$WORK/bob.log"; then joined_hidden=1; fi
  page_cover "${chrome_cdp[alice]}" show
fi
until grep -q "SELFTEST done" "$WORK/alice.log" && grep -q "SELFTEST done" "$WORK/bob.log"; do
  [ "$(date +%s)" -lt "$deadline" ] || { echo "timeout waiting for the self-tests"; break; }
  sleep 1
done

# Both engines log the same lines but quote them differently (Firefox escapes
# the JSON), so normalise once and run every check against that.
extract() { grep -ao 'SELFTEST .*' "$1" | sed 's/", source:.*$//; s/\\"/"/g' > "$2" || true; }
extract "$WORK/alice.log" "$WORK/alice.txt"
extract "$WORK/bob.log" "$WORK/bob.txt"
echo "--- self-test: $blank_loads blank first load(s) tried again"
# The capped-link lane's raw trace rows (share-trace.ts) stay in the kept files: what they say
# is printed below, in one line
echo "--- alice"; grep -v '^SELFTEST trace-' "$WORK/alice.txt" || true
echo "--- bob";   grep -v '^SELFTEST trace-' "$WORK/bob.txt" || true

fail=0
: > "$WORK/fails.txt"
check() { # description file pattern
  if grep -q "$3" "$2"; then echo "PASS $1"; else echo "FAIL $1" | tee -a "$WORK/fails.txt"; fail=1; fi
}
# The voice room's id and the text channel's, as alice made them: a check of a channel's
# messages reads that channel's alone ("hello from alice" is also in "text hello from alice")
channel_of() { # name
  grep -oh "\"channel_id\":[0-9]*,\"name\":\"$1\"" "$WORK/alice.txt" "$WORK/bob.txt" | head -1 | grep -o '[0-9]*' | head -1 || true
}
room_id=$(channel_of e2e)
text_id=$(channel_of e2e-text)
in_room="\"channel_id\":${room_id:-none},"
in_text="\"channel_id\":${text_id:-none},"
check "alice connected"                 "$WORK/alice.txt" 'SELFTEST connected'
check "bob connected"                   "$WORK/bob.txt"   'SELFTEST connected'
check "alice got a media key"           "$WORK/alice.txt" 'media-key-installed'
check "bob got a media key"             "$WORK/bob.txt"   'media-key-installed'
check "bob saw alice speaking"          "$WORK/bob.txt"   'user-speaking.*speaking.*true'
check "bob saw alice stop speaking"     "$WORK/bob.txt"   'user-speaking.*speaking.*false'
check "bob played voice frames"         "$WORK/bob.txt"   'voice-stats.*played.*:[1-9]'
check "alice's channel is 2d"           "$WORK/alice.txt" 'event channel-created.*"name":"e2e".*"proximity":"2d"'
check "bob sees the channel as 2d"      "$WORK/bob.txt"   'event channel-list.*"name":"e2e".*"proximity":"2d"'
# As the desktop app has it: "undefined" is left out here, and kept browsers out of the call after a restart
check "bob gets an absent maker as null" "$WORK/bob.txt"  'event channel-list.*"name":"lobby-chat"[^}]*"created_by":null'
check "alice's spatial maths matches"   "$WORK/alice.txt" 'SELFTEST spatial ok'
check "bob's spatial maths matches"     "$WORK/bob.txt"   'SELFTEST spatial ok'
check "bob placed alice from her beacon" "$WORK/bob.txt"  'event user-position.*"x":3'
check "alice placed bob from his beacon" "$WORK/alice.txt" 'event user-position.*"x":-3'
# Nobody transmits to alice (bob only listens), so her played frames are the
# spatial test's synthetic voice going through the real mixer
check "alice ran the spatial test"      "$WORK/alice.txt" 'spatial-test-started.*"mode":"3d"'
check "alice's mixer played the test"   "$WORK/alice.txt" 'voice-stats.*played.*:[1-9]'
check "bob read alice's channel message" "$WORK/bob.txt"  "channel-chat-message.*$in_room.*\"content\":\"hello from alice\""
check "alice read bob's channel message" "$WORK/alice.txt" "channel-chat-message.*$in_room.*\"content\":\"hello from bob\""
check "bob read alice's DM"             "$WORK/bob.txt"   'direct-chat-message.*dm from alice'
check "alice read bob's DM"             "$WORK/alice.txt" 'direct-chat-message.*dm from bob'
# Files (protocol 13): over HTTPS beside the session, sealed in a worker
if [ "$FILE_KIB" != 0 ]; then
  check "alice stored a file on the relay" "$WORK/alice.txt" 'SELFTEST file-sent'
  check "bob fetched alice's file byte-exact" "$WORK/bob.txt" 'SELFTEST file-fetched.*"ok":true'
fi
# "existing":true is the half that matters: a bob who *created* the channel
# because he beat alice to it also logs source":"invite", and then quietly fails
# the history check three lines down instead of this one.
check "bob joined via the invite link"  "$WORK/bob.txt"   'channel-requested.*"existing":true.*"source":"invite"'
check "bob received channel history"    "$WORK/bob.txt"   "channel-history-received.*$in_room.*\"content\":\"early from alice\""
# The text channel: bob subscribes to it long after the two already hold a
# pairwise session, which is where the group key used to go missing. Every one
# of these failed together when it did.
check "bob joined the text channel"     "$WORK/bob.txt"   'text-channel-joined'
check "bob read alice's text message"   "$WORK/bob.txt"   'text-channel-read.*text hello from alice'
check "bob received the text history"   "$WORK/bob.txt"   "channel-history-received.*$in_text.*\"content\":\"text early from alice\""
check "alice read bob's first text line" "$WORK/alice.txt" 'text-channel-read.*text first from bob'
check "alice read bob's text message"   "$WORK/alice.txt" 'text-channel-read.*text hello from bob'
# The group key (stores/gk.ts's events, which only it sends): who held each channel's keys,
# as bob last heard; no post of either side held back and given up, and no key refused. Off,
# none of its lines at all.
keyholders() { # channel-id
  grep -h "event gk-keyholders {\"channel_id\":$1," "$WORK/bob.txt" | tail -1 |
    grep -o '"name":"[^"]*","online":[a-z]*' | sed 's/"name":"\([^"]*\)","online":true/\1/; s/"name":"\([^"]*\)","online":false/\1 (away)/' |
    paste -sd, - || true
}
if [ "$GK" = 1 ]; then
  # The voice join and the text posts above went under the key: its lines for those channels
  check "bob's voice join went under the group key" "$WORK/bob.txt" "event gk-keyholders {$in_room"
  check "alice wrote in the text channel under it" "$WORK/alice.txt" "event gk-state {$in_text\"state\":\"ok\""
  check "bob read and wrote there under it"  "$WORK/bob.txt"   "event gk-state {$in_text\"state\":\"ok\""
  echo "--- keyholders as bob last heard: voice room ${room_id:-?}: $(keyholders "${room_id:-none}" | grep . || echo none said), text channel ${text_id:-?}: $(keyholders "${text_id:-none}" | grep . || echo none said)"
  if [ "$hide_alice" = 1 ]; then
    check "alice's page was hidden before bob came" "$WORK/alice.txt" 'SELFTEST page-visibility.*"state":"hidden"'
    # Measured, and said: a page in a call keeps its timers on time (Chrome clamps a hidden page's
    # only once it has been silent a while; alice's came 11 s after she left the room), so this
    # is choice 31's fallback, not the clamp. A keyholder's parts going out without timer
    # polling is live-gk.test.ts's; a hidden keyholder in no call is in no lane yet.
    clamp=$(grep -ah 'SELFTEST page-timers-clamped' "$WORK/alice.txt" | head -1 | grep -o '{.*}' || true)
    echo "--- alice's timers while hidden: ${clamp:+clamped $clamp}${clamp:-on time (in a call: not clamped)}"
    if [ "$joined_hidden" = 1 ]; then
      echo "PASS bob joined the room and the text channel while alice's page was hidden"
    else
      echo "FAIL bob's joins did not both land while alice's page was hidden" | tee -a "$WORK/fails.txt"; fail=1
    fi
    check "alice's page was shown again"    "$WORK/alice.txt" 'SELFTEST page-visibility.*"state":"visible"'
  else
    echo "--- alice's page stays shown: $([ "$BROWSER_ALICE" = chromium ] && echo "the capped-link lane" || echo "no DevTools in Firefox")"
  fi
  if grep -q 'event gk-post-dropped\|event gk-state.*"state":"refused"' "$WORK/alice.txt" "$WORK/bob.txt"; then
    echo "FAIL the group key dropped a post or refused one:" | tee -a "$WORK/fails.txt"
    grep -h 'event gk-post-dropped\|event gk-state.*"state":"refused"' "$WORK/alice.txt" "$WORK/bob.txt" | tee -a "$WORK/fails.txt"; fail=1
  fi
elif grep -q 'SELFTEST event gk-' "$WORK/alice.txt" "$WORK/bob.txt"; then
  echo "FAIL a group-key line with the key off:" | tee -a "$WORK/fails.txt"
  grep -h 'SELFTEST event gk-' "$WORK/alice.txt" "$WORK/bob.txt" | head -5 | tee -a "$WORK/fails.txt"; fail=1
fi
if grep -q 'decryption failed' "$WORK/alice.txt" "$WORK/bob.txt"; then
  echo "FAIL a message could not be decrypted:" | tee -a "$WORK/fails.txt"
  grep -h 'decryption failed' "$WORK/alice.txt" "$WORK/bob.txt" | tee -a "$WORK/fails.txt"; fail=1
fi
check "alice became admin"              "$WORK/alice.txt" 'admin-status.*"is_admin":true'
check "bob was kicked by the admin"     "$WORK/bob.txt"   'server-disconnected.*kicked from this server'
check "alice shared her screen"         "$WORK/alice.txt" 'share-started'
check "alice sent video frames"         "$WORK/alice.txt" 'screenshare-stats.*"frames_sent":[1-9]'
check "bob watched the share"           "$WORK/bob.txt"   'watching-screenshare'
check "bob decoded video frames"        "$WORK/bob.txt"   'screenshare-stats.*"frames_recv":[1-9]'
check "bob drew a frame on the canvas"  "$WORK/bob.txt"   'screenshare-stats.*"frames_drawn":[1-9]'
if [ "${CAMERA:-}" = 1 ]; then
  check "alice opened her camera's preview"           "$WORK/alice.txt" 'SELFTEST camera-preview {"live":true}'
  check "alice's camera sent nothing before a viewer" "$WORK/alice.txt" 'SELFTEST camera-before-viewer {"frames_sent":0,"viewers":0}'
  check "alice's camera sent frames"                  "$WORK/alice.txt" 'SELFTEST camera-sent .*"frames_sent":[1-9]'
  check "bob watched alice's camera"                  "$WORK/bob.txt"   'SELFTEST camera-watch-requested'
  check "bob drew alice's camera"                     "$WORK/bob.txt"   'SELFTEST camera-view .*"frames_drawn":[1-9]'
  check "alice's camera closed when she turned it off" "$WORK/alice.txt" 'SELFTEST camera-stopped-device {"ended":true}'
  check "alice's camera closed when she moved to another room" "$WORK/alice.txt" 'SELFTEST camera-moved-device {"ended":true,"on":false}'
  check "alice's camera closed when she left voice"   "$WORK/alice.txt" 'SELFTEST camera-left-device {"ended":true}'
  if grep -q 'event camera-refused\|event camera-error' "$WORK/alice.txt" "$WORK/bob.txt"; then
    echo "FAIL a camera was refused or failed:" | tee -a "$WORK/fails.txt"
    grep -h 'event camera-refused\|event camera-error' "$WORK/alice.txt" "$WORK/bob.txt" | tee -a "$WORK/fails.txt"; fail=1
  fi
fi
if [ "${EDGE:-}" = 1 ]; then
  # Only a relay that lost him (an EdgeFailed, the edge gone) would feed bob itself: then
  # his frames above did not come through the edge
  check "bob watched from the edge"     "$WORK/bob.txt"   'event edge-view.*"state":"ready"'
  if grep -q 'event edge-view.*"state":"failed"' "$WORK/bob.txt" || grep -q 'edge e1 offline' "$WORK/server.log"; then
    echo "FAIL bob's edge failed him, or went:" | tee -a "$WORK/fails.txt"
    grep -h 'event edge-view.*"state":"failed"\|edge e1 offline' "$WORK/bob.txt" "$WORK/server.log" | tee -a "$WORK/fails.txt"; fail=1
  fi
fi
if [ "${EXPECT_LADDER:-}" = 1 ]; then
  # Under the cap: voice first, the picture keeps coming, and the ladder gives way (H3-14)
  ladder=$(node -e '
    const fs = require("fs");
    const TALK = +process.argv[3];
    const rows = (f, what) => fs.readFileSync(f, "utf8").split("\n").filter((l) => l.includes(what))
      .map((l) => JSON.parse(l.slice(l.indexOf("{"), l.lastIndexOf("}") + 1)));
    const voice = rows(process.argv[2], "SELFTEST voice-stats").pop() ?? { played: 0, lost: 1 };
    // Each row with the wall clock its line ends with ("@<ms>")
    const stamped = (f, what) => fs.readFileSync(f, "utf8").split("\n").filter((l) => l.includes(what))
      .map((l) => ({ ...(l.includes("{") ? JSON.parse(l.slice(l.indexOf("{"), l.lastIndexOf("}") + 1)) : {}), t: +l.slice(l.lastIndexOf("@") + 1) }));
    const ticks = stamped(process.argv[2], "SELFTEST voice-tick");
    const talkAt = stamped(process.argv[1], "SELFTEST transmit-started").map((r) => r.t).pop() ?? 0;
    // Loss in [from, from + 4 s], from the counters bob logged around it
    const windowLoss = (from) => {
      const a = ticks.filter((k) => k.t <= from).pop() ?? { played: 0, lost: 0 };
      const b = ticks.find((k) => k.t >= from + 4000) ?? ticks[ticks.length - 1] ?? a;
      const played = b.played - a.played, lost = b.lost - a.lost;
      return { lost, of: played + lost, share: +(lost / Math.max(1, played + lost)).toFixed(4) };
    };
    const seen = rows(process.argv[2], "SELFTEST share-window").map((w) => w.drawn);
    const kbps = rows(process.argv[1], "SELFTEST share-window").map((w) => w.kbps);
    // As her sharer logged it: a step inside one 10 s window shows in no window average
    const steps = (rows(process.argv[1], "SELFTEST share-ladder").pop() ?? { steps: [] }).steps;
    const lost = voice.lost / Math.max(1, voice.played + voice.lost);
    // The first 4 s of talk once video flows; a climb inside the talk, its 4 s
    const videoAt = (steps.find((s) => s.change === "start") ?? { t: 0 }).t;
    const atStart = windowLoss(Math.max(talkAt, videoAt));
    const climb = steps.find((s) => s.change === "up" && s.t >= talkAt && s.t + 4000 <= talkAt + TALK);
    const atClimb = climb ? windowLoss(climb.t) : null;
    const stepped = steps.some((s) => s.change === "down");
    const ladder = steps.map((s) => `${s.change} ${s.level} @${s.at}`).join(", ");
    console.log(JSON.stringify({ lost: +lost.toFixed(4), played: voice.played, atStart, atClimb, drawn: seen, kbps, ladder }));
    console.log(atStart.of >= 150 && atStart.share <= 0.02 ? "PASS" : "FAIL", "bob lost at most 2 % of voice in the first 4 s of talk as the share starts");
    console.log(lost <= 0.02 ? "PASS" : "FAIL", "bob lost at most 2 % of voice under the cap");
    console.log(seen.length >= 2 && seen.every((n) => n > 0) ? "PASS" : "FAIL", "bob drew pictures in every 10 s window");
    console.log(stepped ? "PASS" : "FAIL", "the quality ladder of alice stepped down under the cap");
  ' "$WORK/alice.txt" "$WORK/bob.txt" "${TALK_MS:-4000}")
  echo "--- capped link: $(head -1 <<< "$ladder")"
  # What lay behind those numbers (share-trace.ts, test builds): alice's voice as bob got it in
  # the same 4 s, and her share's first 4 s as it went to her link
  echo "--- capped link trace: $(node -e '
    const fs = require("fs");
    const lines = (f) => fs.readFileSync(f, "utf8").split("\n");
    const body = (l) => JSON.parse(l.slice(l.indexOf(" ", 9) + 1, l.lastIndexOf(" @")));
    const rows = (f, what) => lines(f).filter((l) => l.startsWith(`SELFTEST trace-${what} `)).flatMap(body);
    const A = process.argv[1], B = process.argv[2];
    const ladder = lines(A).filter((l) => l.startsWith("SELFTEST share-ladder ")).map(body).pop() ?? { steps: [] };
    const videoAt = (ladder.steps.find((s) => s.change === "start") ?? { t: 0 }).t;
    const talk = lines(A).find((l) => l.startsWith("SELFTEST transmit-started"));
    const from = Math.max(videoAt, talk ? +talk.slice(talk.lastIndexOf("@") + 1) : 0);
    const heard = new Map();
    for (const [, seq, at] of rows(B, "voice-in")) heard.set(seq, at);
    const out = rows(A, "voice-out").filter(([, at]) => at >= from && at < from + 4000);
    const late = out.filter(([seq]) => heard.has(seq)).map(([seq, at]) => heard.get(seq) - at).sort((x, y) => x - y);
    const pick = (xs, q) => (xs.length ? Math.round(xs[Math.min(xs.length - 1, Math.floor(q * xs.length))]) : null);
    const frames = rows(A, "frames").filter(([at]) => at >= videoAt && at < videoAt + 4000);
    const closed = rows(A, "writes").filter(([at, , , end]) => at >= videoAt && at < videoAt + 4000 && end > 0).map(([at, , , end]) => end - at).sort((x, y) => x - y);
    console.log(JSON.stringify({
      voice: { sent: out.length, never_came: out.filter(([seq]) => !heard.has(seq)).length, one_way_ms: { p50: pick(late, 0.5), p90: pick(late, 0.9), max: pick(late, 1) } },
      video_first_4s: { frames: frames.filter((f) => f[4]).length, kbps: Math.round(frames.filter((f) => f[4]).reduce((n, f) => n + f[1], 0) * 8 / 4000), keys: frames.filter((f) => f[2]).length,
        stream_done_ms: { p50: pick(closed, 0.5), max: pick(closed, 1) } },
      paced_skips: ladder.paced_skips ?? null,
    }));
  ' "$WORK/alice.txt" "$WORK/bob.txt" 2>&1 | head -1)"
  while read -r verdict what; do
    echo "$verdict $what"
    if [ "$verdict" != PASS ]; then echo "FAIL $what" >> "$WORK/fails.txt"; fail=1; fi
  done < <(tail -n +2 <<< "$ladder")
  # What bob saw (row 6.3): how long his picture stood still and how far behind alice's capture it was, against
  # limits far past what 1.16 does here (tools/lane-share-view.mjs says which and why)
  if ! view=$(node tools/lane-share-view.mjs "$WORK/alice.txt" "$WORK/bob.txt" 2>&1); then
    view=$(printf '%s\nFAIL tools/lane-share-view.mjs failed: %s' "$(head -1 <<< "$view")" "$(tail -n +2 <<< "$view" | tr '\n' ' ')")
  fi
  echo "--- capped link view: $(head -1 <<< "$view")"
  while read -r verdict what; do
    echo "$verdict $what"
    if [ "$verdict" != PASS ]; then echo "FAIL $what" >> "$WORK/fails.txt"; fail=1; fi
  done < <(tail -n +2 <<< "$view")
fi
if grep -q 'screenshare-error' "$WORK/alice.txt" "$WORK/bob.txt"; then
  echo "FAIL screen share error reported:" | tee -a "$WORK/fails.txt"
  grep -h 'screenshare-error' "$WORK/alice.txt" "$WORK/bob.txt" | tee -a "$WORK/fails.txt"; fail=1
fi
# bob's connection loss is the kick; alice must stay connected until she leaves
if grep -q 'SELFTEST error' "$WORK/alice.txt" "$WORK/bob.txt" || grep -q 'connection-lost' "$WORK/alice.txt"; then
  echo "FAIL errors/connection loss reported:" | tee -a "$WORK/fails.txt"
  grep -h 'connection-lost\|SELFTEST error' "$WORK/alice.txt" "$WORK/bob.txt" | tee -a "$WORK/fails.txt"; fail=1
fi

# Which way the sessions really went. A side asked onto TCP must have got
# there, and with both on QUIC none may have fallen back: the race would
# otherwise hide a broken QUIC path behind a passing run. With UDP blocked,
# both must have fallen back.
tunnels=$(grep -c 'session established over the TCP fallback' "$WORK/server.log" || true)
if [ "${EXPECT_FALLBACK:-}" = 1 ]; then
  if [ "$tunnels" -ge 2 ]; then
    echo "PASS both sessions fell back to TCP with UDP blocked"
  else
    echo "FAIL $tunnels of 2 sessions fell back to TCP with UDP blocked" | tee -a "$WORK/fails.txt"; fail=1
  fi
elif [ "$TRANSPORT_ALICE" = tcp ] || [ "$TRANSPORT_BOB" = tcp ]; then
  check "sessions ran over the TCP fallback" "$WORK/server.log" 'session established over the TCP fallback'
elif [ "$tunnels" -gt 0 ]; then
  echo "FAIL $tunnels session(s) fell back to TCP in a QUIC run" | tee -a "$WORK/fails.txt"; fail=1
fi

# The self-test above never renders a component: it drives the backend through
# the same invoke()/listen() surface the UI uses. test-ui.mjs clicks the real
# Svelte UI over the DevTools protocol, which is where a duplicate key in a
# keyed {#each} throws and wedges the window. Chromium only — Firefox has no CDP.
if [ "${UI_TEST:-1}" = 0 ]; then
  echo "--- UI regression skipped (UI_TEST=0)"
elif [ "$BROWSER_ALICE" = chromium ] || [ "$BROWSER_BOB" = chromium ]; then
  UI_CDP="${UI_CDP:-9229}"
  # Two browsers: the accounts lane in test-ui.mjs runs beside its others.
  # Timers on time in the tabs behind (they still get no frames): which tab is in
  # front follows the last real input, and a debounce there must not take a second.
  # No check is about a throttled timer.
  ui_browsers=()
  for cdp in "$UI_CDP" "$((UI_CDP + 1))"; do
    "$CHROME" --headless=new --no-sandbox --disable-gpu --ignore-certificate-errors \
      --use-fake-ui-for-media-stream --use-fake-device-for-media-stream \
      --autoplay-policy=no-user-gesture-required --disable-background-timer-throttling \
      --log-net-log="$WORK/ui-netlog-$cdp.json" \
      --remote-debugging-port="$cdp" --user-data-dir="$WORK/profile-ui-$cdp" about:blank > "$WORK/ui-browser-$cdp.log" 2>&1 &
    ui_browsers+=($!)
    for _ in $(seq 1 50); do
      curl -s "http://127.0.0.1:$cdp/json/version" > /dev/null 2>&1 && break
      sleep 0.2
    done
  done

  # A new lane is one add_lane. Base ports are 200 apart: a lane's relays take its
  # base and the next one, its browsers +100 and up (moderation has reached +110),
  # and side by side they must not meet. The next lane takes the next multiple.
  lanes=()
  declare -A lane_args lane_heading lane_passed lane_failed lane_pid
  add_lane() { # name "script args" heading says-when-passed says-when-failed
    if [ -n "${UI_LANES:-}" ] && [[ " $UI_LANES " != *" $1 "* ]]; then return; fi
    lanes+=("$1"); lane_args[$1]=$2; lane_heading[$1]=$3; lane_passed[$1]=$4; lane_failed[$1]=$5
  }
  add_lane ui "test-ui.mjs $TCP_PORT $UI_CDP $TCP_PORT2 $TCP_PORT3 $((UI_CDP + 1))" "UI regression (test-ui.mjs)" \
    "the UI survives creating and configuring a proximity channel" "the UI regression test"
  add_lane provider "test-provider.mjs $((TCP_PORT + 200))" "Sign-in with a provider (test-provider.mjs)" \
    "sign-in with a provider, in real browsers" "the provider sign-in lane"
  add_lane community "test-community.mjs $((TCP_PORT + 400))" "Community basics (test-community.mjs)" \
    "community basics, in real browsers" "the community lane"
  add_lane moderation "test-moderation.mjs $((TCP_PORT + 600))" "Moderation and safety (test-moderation.mjs)" \
    "moderation and safety, in real browsers" "the moderation lane"
  add_lane move "test-move.mjs $((TCP_PORT + 800))" "The move from Discord (test-move.mjs)" \
    "the move from Discord, in real browsers" "the move lane"
  # exec: the job's pid has to be node itself, which the EXIT trap can stop.
  # TMPDIR: profiles and downloads go with $WORK.
  # RELAY_LOG: a lane that starts its own relay logs it there, at debug, so a failure can say
  # what the relay refused or ended at that moment (lane_verdict)
  # shellcheck disable=SC2086
  run_lane() { RELAY_LOG="$WORK/$1-relay.log" RUST_LOG="${RUST_LOG:-voipc_server=debug,voipc_relay=debug,accounts=info}" CHROME="$CHROME" TMPDIR="$WORK" exec node "$SCRIPT_DIR/"${lane_args[$1]}; }
  # A lane has ended: its verdict, and on a failure what it said goes to fails.txt
  lane_verdict() { # name exit-status
    # On every run, green too: connections and QUIC sessions (web.rs logs those as sessions)
    # the lane's relay refused, and first loads that stayed blank and were tried again. A near
    # miss shows here before it fails a run.
    local refused=0 blank=0
    if [ -s "$WORK/$1-relay.log" ]; then
      refused=$(sed 's/\x1b\[[0-9;]*m//g' "$WORK/$1-relay.log" | grep -cE 'rejecting (connection|session)' || true)
    fi
    blank=$(grep -c '^NOTE a first page load stayed blank' "$WORK/$1.txt" 2>/dev/null || true)
    verifier=$(grep -c '^NOTE chrome lost a file of the page' "$WORK/$1.txt" 2>/dev/null || true)
    # test-cdp.mjs: waits over 10 s (SLOW), and waits that ran out (TIMEOUT: in a run that
    # passes, a probe in disguise that costs its full limit)
    local slow timeout
    slow=$(grep -c '^SLOW ' "$WORK/$1.txt" 2>/dev/null || true)
    timeout=$(grep -c '^TIMEOUT ' "$WORK/$1.txt" 2>/dev/null || true)
    echo "--- $1: relay refused ${refused:-0} connection(s) or session(s), ${blank:-0} blank first load(s) tried again, ${verifier:-0} load(s) again after chrome lost a file of the page, ${slow:-0} slow wait(s), ${timeout:-0} wait(s) ran out"
    if [ "${refused:-0}" != 0 ]; then
      sed 's/\x1b\[[0-9;]*m//g' "$WORK/$1-relay.log" | grep -E 'rejecting (connection|session)' | sed -E 's/.*rejecting (connection|session): /\1: /' | sort | uniq -c
    fi
    if [ "$2" = 0 ]; then
      echo "PASS ${lane_passed[$1]}"
    else
      echo "FAIL ${lane_failed[$1]}" | tee -a "$WORK/fails.txt"
      # 40: a timeout's diagnosis (test-cdp.mjs diagnose) is several lines of its own
      { grep '^FAIL' "$WORK/$1.txt"; grep -v '^PASS\|^FAIL' "$WORK/$1.txt" | tail -n 40; } >> "$WORK/fails.txt" || true
      if [ -s "$WORK/$1-relay.log" ]; then
        echo "--- $1's relay: what it refused, ended or warned of"
        sed 's/\x1b\[[0-9;]*m//g' "$WORK/$1-relay.log" | grep -E 'WARN|ERROR|rejecting|refusing|connection ended' | tail -n 40 || true
      fi
      fail=1
    fi
    if [ "$1" = ui ]; then kill "${ui_browsers[@]}" 2>/dev/null || true; fi
    echo "--- $1 ended at ${SECONDS}s"
  }

  # test-ui.mjs starts with the others, not after them: it reads what the self-test
  # left behind, and an empty channel goes after empty_channel_timeout_secs (5
  # minutes). 2>&1 everywhere: a crash's stack trace goes to stderr, and it is the
  # whole story.
  side_by_side="${SIDE_BY_SIDE:-}"
  if [ -z "$side_by_side" ]; then
    if [ "$(nproc)" -ge 8 ]; then side_by_side=1; else side_by_side=0; fi
  fi
  if [ "$side_by_side" = 1 ]; then
    echo "--- ${#lanes[@]} lanes side by side on $(nproc) cores; each prints whole when it ends"
    for lane in "${lanes[@]}"; do
      run_lane "$lane" > "$WORK/$lane.txt" 2>&1 &
      lane_pid[$lane]=$!
      # Their relays and browsers come up hardest: all at once on 4 cores, one lost its
      # first connection. A lane takes minutes, so this costs next to nothing.
      sleep 5
    done
    lanes_running=("${lanes[@]}")
    while [ "${#lanes_running[@]}" -gt 0 ]; do
      sleep 1
      still=()
      for lane in "${lanes_running[@]}"; do
        if kill -0 "${lane_pid[$lane]}" 2>/dev/null; then still+=("$lane"); continue; fi
        echo "--- ${lane_heading[$lane]}"
        cat "$WORK/$lane.txt"
        if wait "${lane_pid[$lane]}"; then status=0; else status=$?; fi
        lane_verdict "$lane" "$status"
      done
      lanes_running=("${still[@]}")
    done
  else
    for lane in "${lanes[@]}"; do
      echo "--- ${lane_heading[$lane]}"
      # tee: here a hang still shows how far it got
      if run_lane "$lane" 2>&1 | tee "$WORK/$lane.txt"; then status=0; else status=$?; fi
      lane_verdict "$lane" "$status"
    done
  fi
else
  echo "--- UI regression skipped (needs Chromium for the DevTools protocol)"
fi

udp_drops_after=$(udp_drops)
udp_dropped=$(( ${udp_drops_after:-0} - ${udp_drops_before:-0} ))
echo "--- UDP packets dropped for a full socket buffer during this run: $udp_dropped"
echo "--- server log tail"; tail -20 "$WORK/server.log"

# Everything above is in the job log; the failure goes into an annotation too
# (annotate, at the top).
if [ "$fail" -ne 0 ]; then
  annotate "test-web $BROWSER_ALICE -> $BROWSER_BOB" "$(
    cat "$WORK/fails.txt"
    echo "--- UDP packets dropped for a full socket buffer during this run: $udp_dropped"
    echo "--- alice"; grep -v '^SELFTEST trace-' "$WORK/alice.txt" | tail -20
    echo "--- bob";   grep -v '^SELFTEST trace-' "$WORK/bob.txt" | tail -20)"
fi
exit $fail
