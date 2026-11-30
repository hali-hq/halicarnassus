#!/usr/bin/env bash
# Build the debug APK and install it on the user's phone over wireless adb,
# then open the app. Agents: use this rather than calling adb yourself.
#
#   mobile/android/install-phone.sh                  # build, find the phone, install, open
#   mobile/android/install-phone.sh 192.168.1.40:44817 # a known address
#   mobile/android/install-phone.sh --no-build       # install the APK already built
#   mobile/android/install-phone.sh --find           # only find and connect the phone
#
# It runs its own adb server on port 5039 (and stops it, if it started it). The default
# server (5037) gets "No route to host" from the phone: macOS keeps the
# long-running daemon off the local network. Don't kill that one; emulators use
# it. Without an address, it finds the phone through mDNS (Wireless debugging
# advertises `_adb-tls-connect._tcp`); the Mac is already paired, so no pairing
# code is needed. A phone plugged in over USB works too.
#
# It needs the network, so run it outside the sandbox. If it finds no phone,
# ask the user to turn on Settings → Developer options → Wireless debugging.

set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
APP=com.halicarnassus.android
APK=$HERE/app/build/outputs/apk/debug/app-debug.apk
export ANDROID_HOME=${ANDROID_HOME:-/opt/homebrew/share/android-commandlinetools}
export JAVA_HOME=${JAVA_HOME:-/opt/homebrew/opt/openjdk@21}
export ADB_SERVER_SOCKET=tcp:localhost:5039
ADB=$ANDROID_HOME/platform-tools/adb

build=1
find=0
address=
for arg in "$@"; do
  case $arg in
    --no-build) build=0 ;;
    --find) find=1 build=0 ;;
    -h | --help) sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    -*) echo "unknown option: $arg" >&2; exit 2 ;;
    *) address=$arg ;;
  esac
done

TMP=$(mktemp -d /tmp/hal-install-phone.XXXXXX)
# Stop the server afterwards only if this run started it: another thread may
# be using one it started.
ours=0
nc -z localhost 5039 2>/dev/null || ours=1
cleanup() {
  [ "$ours" = 0 ] || "$ADB" kill-server >/dev/null 2>&1 || true
  rm -rf "$TMP"
}
trap cleanup EXIT

# Run a command that never exits on its own (dns-sd) for a few seconds and
# print what it said.
listen() {
  local seconds=$1 out
  shift
  out=$TMP/listen.$RANDOM
  "$@" >"$out" 2>&1 &
  local pid=$!
  sleep "$seconds"
  kill "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  cat "$out"
}

# Every phone advertising wireless debugging, as ip:port lines.
discover() {
  local name target host port ip
  listen 3 dns-sd -B _adb-tls-connect._tcp local. |
    awk '$2 == "Add" { print $NF }' | sort -u |
    while read -r name; do
      target=$(listen 2 dns-sd -L "$name" _adb-tls-connect._tcp local. |
        sed -n 's/.*can be reached at \([^ ]*\) .*/\1/p' | head -n 1)
      [ -n "$target" ] || continue
      host=${target%:*}
      port=${target##*:}
      ip=$(listen 2 dns-sd -G v4 "$host" |
        grep -Eo '([0-9]{1,3}\.){3}[0-9]{1,3}' | head -n 1)
      echo "${ip:-$host}:$port"
    done
}

if [ "$build" = 1 ]; then
  (cd "$HERE" && ./gradlew --quiet assembleDebug)
fi
[ "$find" = 1 ] || [ -f "$APK" ] || { echo "no APK at $APK: build it first (drop --no-build)" >&2; exit 1; }

"$ADB" start-server >/dev/null 2>&1

# A phone on USB, if one is plugged in.
serial=$("$ADB" devices | awk 'NR > 1 && $2 == "device" && $1 !~ /^emulator-/ && $1 !~ /:/ { print $1; exit }')

if [ -z "$serial" ]; then
  if [ -z "$address" ]; then
    echo "Looking for the phone (wireless debugging)…"
    address=$(discover | head -n 1)
  fi
  if [ -z "$address" ]; then
    echo "No phone found. Ask the user to turn on Wireless debugging" >&2
    echo "(Settings → Developer options), or pass its ip:port." >&2
    exit 1
  fi
  "$ADB" connect "$address" | grep -q 'connected to' || {
    echo "adb couldn't connect to $address" >&2
    exit 1
  }
  serial=$address
fi

model=$("$ADB" -s "$serial" shell getprop ro.product.model | tr -d '\r')
if [ "$find" = 1 ]; then
  echo "Found $model at $serial."
  exit 0
fi
echo "Installing on $serial ($model)…"
"$ADB" -s "$serial" install -r "$APK"
"$ADB" -s "$serial" shell am start -n "$APP/.MainActivity" >/dev/null
echo "Installed and opened $APP."
