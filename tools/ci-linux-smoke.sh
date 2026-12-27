#!/usr/bin/env bash
# Starts the release's Linux packages on a machine that did not build them: the AppImage as it
# is, then, where there is apt, the .deb installed with it. Each has to stay up for 20 s on a
# virtual display, its WebView's process too. On the runner (Ubuntu 24.04, sudo) and as root in
# the containers of the other systems people use (release.yml, linux-smoke): package names and
# library versions differ there, which is what broke before 1.18.
#
#   tools/ci-linux-smoke.sh <directory of the AppImage> <directory of the .deb>
set -euo pipefail
appimage=$(realpath "$1"/*.AppImage)
deb=$(realpath "$2"/*.deb)

if [ "$(id -u)" = 0 ]; then sudo() { "$@"; }; fi

# A desktop has these; the AppImage leaves them to it (tools/tasks/bundle-libs.mjs, EXCLUDE)
if command -v apt-get > /dev/null; then
  if [ "$(id -u)" = 0 ]; then apt-get update -q; fi
  desktop=(xvfb xauth dbus-daemon procps file libegl1 libgl1 libgles2 libgbm1 libva2 libasound2t64
    libpipewire-0.3-0t64 fonts-dejavu-core)
  if [ "$(id -u)" = 0 ]; then
    DEBIAN_FRONTEND=noninteractive apt-get install -y -q "${desktop[@]}" < /dev/null
  else
    bash "$(dirname "$0")/ci-apt.sh" "${desktop[@]}"
  fi
elif command -v dnf > /dev/null; then
  dnf install -y -q xorg-x11-server-Xvfb xauth dbus-daemon procps-ng findutils mesa-libEGL mesa-libGL mesa-libgbm \
    libglvnd-gles libva alsa-lib pipewire-libs dejavu-sans-fonts
else
  pacman -Syu --noconfirm --needed xorg-server-xvfb xorg-xauth dbus procps-ng mesa libglvnd libva alsa-lib \
    libpipewire ttf-dejavu
fi

# stays_up <name> <command>: `timeout` ends it after 20 s and answers 124; any other answer is
# an app that ended by itself. A WebView that dies leaves the app running with a blank window.
stays_up() {
  local name=$1 home rc=0 view=gone
  shift
  home=$(mktemp -d)
  env HOME="$home" XDG_CONFIG_HOME="$home/config" XDG_DATA_HOME="$home/data" \
    xvfb-run -a dbus-run-session -- timeout -k 5 20 "$@" > "$home/out.log" 2>&1 &
  sleep 15
  if pgrep -f WebKitWebProcess > /dev/null; then view=up; fi
  wait $! || rc=$?
  tail -40 "$home/out.log"
  if [ "$rc" != 124 ] || [ "$view" != up ]; then
    echo "$name did not stay up: its exit code is $rc (124 is up until stopped), its WebView was $view"
    exit 1
  fi
  echo "[ok] $name stayed up"
}

chmod +x "$appimage"
# Ubuntu's sound and PipeWire libraries find their plugins on Ubuntu only, so it runs well here
# with them and has no sound, share or camera on Arch or Fedora (until 1.18.0-rc.3)
inside=$(mktemp -d)
(cd "$inside" && for lib in libasound libpipewire-0.3; do "$appimage" --appimage-extract "usr/lib/$lib.so*" > /dev/null; done)
if [ -n "$(find "$inside" -name '*.so*')" ]; then
  find "$inside" -name '*.so*'
  echo "the AppImage carries libraries that have to be the host's"
  exit 1
fi
stays_up "the AppImage" env APPIMAGE_EXTRACT_AND_RUN=1 "$appimage"

command -v apt-get > /dev/null || exit 0
sudo apt-get install -y -q "$deb" < /dev/null
bin=/usr/bin/voipc-client
if ldd "$bin" | grep 'not found'; then
  echo "the .deb leaves libraries unresolved"
  exit 1
fi
stays_up "the installed .deb" "$bin"
