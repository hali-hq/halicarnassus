#!/usr/bin/env bash
# An end-to-end smoke test of the iOS app on the Simulator, against two fake
# hosts (mobile/core/fake-host): refuse a bad pairing code, pair with one
# (comparing the codes) and see the drawer with its projects, pair the
# second from the drawer and switch between them, open a project's hub and
# unfold a subthread, slide a thread over it and drag it away, start again
# (reconnecting with the tokens kept in the Keychain, the fold kept), and
# unpair each Mac. Against a third, plugin views (PluginViewsUITests): a
# project panel tab and Customize tabs, an interactive panel's input, list,
# split, menu, refused capability and commands, a conversation's panels
# pane, an app panel from the drawer and its chart full screen, and nested
# slots. Against a fourth, the conversation (ThreadUITests): a long
# transcript read further back, a message sent and streamed, Stop, the
# model and context sheets, a thread's and a new thread's drafts kept
# across a restart, tool groups, plugin-drawn code blocks, an approval and
# questions answered, and a new thread started from its draft. Against a
# fifth, Settings (SettingsUITests): the theme and text size from the
# pairing screen, kept across a restart, Settings with its Mac,
# notifications and Appearance, themes on the hub and a thread, an
# alternate app icon, and a notification for a thread finishing while the
# app is in the background, tapped to open it. The Swift side's unit tests
# run too (HalTests).
#
#   mobile/ios/smoke-test.sh                  # light appearance
#   mobile/ios/smoke-test.sh --shots <dir>    # also light and dark screenshots of each step
#
# It runs on a Simulator device of its own, `hal-ios-smoke` (or
# $HAL_IOS_DEVICE, so parallel runs keep apart; made the first
# time, on the newest iOS runtime installed), booted headless: no Simulator
# window comes up. It shuts the device down if it booted it, and leaves no
# fake host running. The xcodebuild log and result bundle of a failed run are
# kept in $OUT (default /tmp/hal-ios-smoke; it must be under /tmp, since the
# script empties it). `xcrun simctl delete hal-ios-smoke` removes the device.
#
# Needs: Xcode with an iOS Simulator runtime, xcodegen, rustup's
# aarch64-apple-ios and aarch64-apple-ios-sim targets (see README.md).

set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
CORE=$HERE/../core
OUT=${OUT:-/tmp/hal-ios-smoke}
# HAL_IOS_DEVICE: another scratch device, for runs side by side. Never a
# device you use: the tests reset the app's pairings and its appearance.
DEVICE_NAME=${HAL_IOS_DEVICE:-hal-ios-smoke}
DERIVED=$HERE/build/DerivedData
SHOTS=""
case "${1:-}" in
  "") ;;
  --shots)
    [ -n "${2:-}" ] || { echo "usage: $0 [--shots <dir>]" >&2; exit 2; }
    SHOTS=$(mkdir -p "$2" && cd "$2" && pwd)
    ;;
  *) echo "usage: $0 [--shots <dir>]" >&2; exit 2 ;;
esac
# It's emptied: only ever a folder of its own under /tmp.
case "$OUT" in
  /tmp/?*|/private/tmp/?*) ;;
  *) echo "OUT must be a folder under /tmp, not $OUT" >&2; exit 2 ;;
esac
case "$OUT" in
  *..*) echo "OUT must not contain ..: $OUT" >&2; exit 2 ;;
esac
rm -rf "$OUT"
mkdir -p "$OUT"

host_pids=""
booted_here=false
udid=""
cleanup() {
  stop_hosts
  if [ -n "$udid" ]; then
    xcrun simctl ui "$udid" appearance light >/dev/null 2>&1 || true
    if $booted_here; then
      xcrun simctl shutdown "$udid" >/dev/null 2>&1 || true
    fi
  fi
}
trap cleanup EXIT

fail() {
  echo "FAIL: $*  (logs: $OUT)" >&2
  exit 1
}

stop_hosts() {
  local pid
  for pid in $host_pids; do
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  done
  host_pids=""
}

# A free TCP port on loopback.
free_port() {
  python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'
}

# Start a fake host named $2 offering its loopback address (the Simulator
# shares the Mac's network), logging to $OUT/$1.log, and set $link to its
# pairing text. Any more arguments go to the fake host.
start_host() {
  local log="$OUT/$1.log" name=$2 port
  shift 2
  port=$(free_port)
  "$fake_host" --port "$port" --lan "127.0.0.1:$port" --name "$name" "$@" > "$log" 2>&1 &
  local pid=$!
  host_pids="$host_pids $pid"
  link=""
  for _ in $(seq 1 50); do
    link=$(sed -n 's/^pairing link: //p' "$log")
    [ -n "$link" ] && return
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.2
  done
  fail "the fake host $name didn't start"
}

echo "== building the core, the fake host and the app"
# The Debug app's core, as the Xcode build that follows picks.
"$HERE/build-core.sh" --debug
(cd "$CORE" && cargo build -q -p fake-host)
target_dir=$(cd "$CORE" && cargo metadata --format-version 1 --no-deps \
  | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
fake_host=$target_dir/debug/fake-host
[ -x "$fake_host" ] || fail "no fake host at $fake_host"
(cd "$HERE" && xcodegen generate --quiet)
xcodebuild -project "$HERE/Hal.xcodeproj" -scheme Hal -derivedDataPath "$DERIVED" \
  -destination 'generic/platform=iOS Simulator' build-for-testing > "$OUT/build.log" 2>&1 \
  || { tail -30 "$OUT/build.log" >&2; fail "the build failed"; }

echo "== the Simulator device"
udid=$(xcrun simctl list devices -j | python3 -c '
import json, sys
for runtime, devices in json.load(sys.stdin)["devices"].items():
    for d in devices:
        if d["name"] == sys.argv[1] and d["isAvailable"]:
            print(d["udid"]); sys.exit()
' "$DEVICE_NAME")
if [ -z "$udid" ]; then
  runtime=$(xcrun simctl list runtimes -j | python3 -c '
import json, re, sys
ios = [r for r in json.load(sys.stdin)["runtimes"]
       if r["isAvailable"] and re.fullmatch(r"com\.apple\.CoreSimulator\.SimRuntime\.iOS-[0-9-]+", r["identifier"])]
ios.sort(key=lambda r: [int(p) for p in r["version"].split(".")])
print(ios[-1]["identifier"] if ios else "")
')
  [ -n "$runtime" ] || fail "no iOS Simulator runtime is installed"
  for type in iPhone-17-Pro iPhone-18-Pro iPhone-16-Pro; do
    udid=$(xcrun simctl create "$DEVICE_NAME" "com.apple.CoreSimulator.SimDeviceType.$type" "$runtime" 2>/dev/null) && break
  done
  [ -n "$udid" ] || fail "couldn't create the $DEVICE_NAME device on $runtime"
  echo "created $DEVICE_NAME ($udid)"
fi
state=$(xcrun simctl list devices -j | python3 -c '
import json, sys
for devices in json.load(sys.stdin)["devices"].values():
    for d in devices:
        if d["udid"] == sys.argv[1]: print(d["state"])
' "$udid")
if [ "$state" != "Booted" ]; then
  # Headless: `simctl boot` starts the device without the Simulator app.
  xcrun simctl boot "$udid"
  booted_here=true
fi
xcrun simctl bootstatus "$udid" > /dev/null

# Run the tests against two fresh fake hosts, in the appearance $1.
run_tests() {
  local appearance=$1 first second third fourth fifth
  xcrun simctl ui "$udid" appearance "$appearance"
  # A fresh install: iOS asks for notifications again, and the icon is the
  # original (the tests reset the rest).
  xcrun simctl uninstall "$udid" com.halicarnassus.ios >/dev/null 2>&1 || true
  start_host fake-host "Fake Mac"
  first=$link
  # Enough projects for the drawer to scroll.
  start_host fake-host-2 "Studio Mac" --extra-projects 14
  second=$link
  # Plugin views, paired on their own (a pairing code is used once).
  start_host fake-host-3 "Plugin Mac"
  third=$link
  # The conversation's own, its replies streaming slowly enough to stop one.
  start_host fake-host-4 "Thread Mac" --chunk-ms 800
  fourth=$link
  # Settings and notifications: a reply that ends while the app's away.
  start_host fake-host-5 "Settings Mac" --chunk-ms 300
  fifth=$link
  echo "== two Macs, plugin views, the conversation and Settings ($appearance)"
  local only=(-only-testing:HalUITests)
  [ "$appearance" = light ] && only+=(-only-testing:HalTests)
  local result="$OUT/tests-$appearance.xcresult"
  if ! TEST_RUNNER_HAL_PAIR_LINK="$first" TEST_RUNNER_HAL_PAIR_LINK_2="$second" \
    TEST_RUNNER_HAL_PAIR_LINK_3="$third" TEST_RUNNER_HAL_PAIR_LINK_4="$fourth" \
    TEST_RUNNER_HAL_PAIR_LINK_5="$fifth" \
    TEST_RUNNER_HAL_SHOT_DIR="$SHOTS" TEST_RUNNER_HAL_SHOT_TAG="$appearance" \
    xcodebuild -project "$HERE/Hal.xcodeproj" -scheme Hal -derivedDataPath "$DERIVED" \
      -destination "id=$udid" -resultBundlePath "$result" "${only[@]}" \
      test-without-building > "$OUT/test-$appearance.log" 2>&1; then
    grep -E 'error:|failed|Failing' "$OUT/test-$appearance.log" | head -20 >&2 || true
    fail "the tests failed ($appearance)"
  fi
  # Each bundle's result: "Test Suite 'HalTests.xctest' passed …" and its count.
  grep -A1 -E "Test Suite '.*\.xctest' (passed|failed)" "$OUT/test-$appearance.log" | grep -v '^--$' || true
  grep -q 'conn [0-9]*: open' "$OUT/fake-host.log" || fail "the app never reached the first fake host"
  grep -q 'conn [0-9]*: open' "$OUT/fake-host-2.log" || fail "the app never reached the second fake host"
  grep -q 'conn [0-9]*: open' "$OUT/fake-host-3.log" || fail "the app never reached the third fake host"
  grep -q 'conn [0-9]*: open' "$OUT/fake-host-4.log" || fail "the app never reached the fourth fake host"
  grep -q 'conn [0-9]*: open' "$OUT/fake-host-5.log" || fail "the app never reached the fifth fake host"
  # Read further back once, not all the way to the start in a chain.
  local earlier
  earlier=$(grep -c 'EarlierItems' "$OUT/fake-host-4.log" || true)
  [ "$earlier" -ge 1 ] && [ "$earlier" -le 2 ] || fail "read further back $earlier times (expected 1 or 2)"
  stop_hosts
}

if [ -n "$SHOTS" ]; then
  # Unset, the tests save nothing.
  run_tests light
  run_tests dark
  echo "screenshots: $SHOTS"
else
  run_tests light
fi

rm -rf "$OUT"
echo PASS
