#!/usr/bin/env bash
# An end-to-end smoke test of the iOS app on the Simulator, against fake
# hosts (mobile/core/fake-host), each test class pairing with fake hosts of
# its own, the classes running side by side on Simulator devices of their
# own:
#
# - HalUITests, against two: refuse a bad pairing code, pair with one
#   (comparing the codes) and see the drawer with its projects, pair the
#   second from the drawer and switch between them, open a project's hub and
#   unfold a subthread, slide a thread over it and drag it away, start again
#   (reconnecting with the tokens kept in the Keychain, the fold kept), and
#   unpair each Mac.
# - PluginViewsUITests: a project panel tab and Customize tabs, an
#   interactive panel's input, list, split, menu, refused capability and
#   commands, a conversation's panels pane, an app panel from the drawer and
#   its chart full screen, and nested slots.
# - ThreadUITests: a long transcript read further back, a message sent and
#   streamed, Stop, the model and context sheets, a thread's and a new
#   thread's drafts kept across a restart, tool groups, plugin-drawn code
#   blocks, an approval and questions answered, and a new thread started
#   from its draft.
# - SettingsUITests: the theme and text size from the pairing screen, kept
#   across a restart, Settings with its Mac, notifications and Appearance,
#   themes on the hub and a thread, an alternate app icon, and a
#   notification for a thread finishing while the app is in the background,
#   tapped to open it.
# - ArchiveUITests: the hub's Archived view, an archived thread read only
#   and restored, a busy thread archived after asking (and Undo), one
#   archived from its header, and one deleted from the archive.
# - ProjectlessUITests: a Mac with no projects: the "No project" group in the
#   drawer, a chat started there with no worktree offered, and one archived
#   and restored.
# - CodeBlocksUITests: a long reply's diff blocks, every line shown.
# - HalTests: the Swift side's unit tests.
#
# The full suite runs once, in light. With --shots, every step's screenshot
# is saved in light, and DesignShotsUITests visits each main screen once in
# light and dark (`<dir>/screens`): the dark pass.
#
#   mobile/ios/smoke-test.sh                       # the full suite, in light
#   mobile/ios/smoke-test.sh --only ThreadUITests  # some classes (comma-separated)
#   mobile/ios/smoke-test.sh --shots <dir>         # screenshots too, light and dark
#   mobile/ios/smoke-test.sh --dark-full           # the full suite in dark as well
#
# Devices: $HAL_IOS_DEVICE (default `hal-ios-smoke`) is a template, made
# the first time on the newest iOS runtime and never booted (erased if an
# older smoke test installed the app on it, and only if its name starts
# with `hal-`). Each run clones it once per
# worker (`<template>-run-<pid>-<n>`, so runs from different worktrees don't
# collide) and boots the clones headless (no Simulator window) while the app
# builds. $HAL_IOS_WORKERS sets how many (default: a quarter of the cores, 2
# to 3, and no more than there are classes). The run deletes them when it
# ends, also on failure or Ctrl-C, and stops its fake hosts. A run killed
# outright (SIGKILL) can't: the next run deletes its devices and stops its
# fake hosts and xcodebuilds (/tmp/hal-ios-smoke-runs/<pid> lists what each
# run has going). Each class's xcodebuild log and result bundle go in $OUT
# (default /tmp/hal-ios-smoke-<pid>, printed at the start; it must be a
# folder of its own under /tmp, since the script empties it), kept when the
# run fails, or always with KEEP_LOGS=1. --shots must be outside it.
# `xcrun simctl delete hal-ios-smoke` removes the template.
#
# A class whose log stops growing for $HAL_IOS_STALL_SECONDS (default 480;
# every UI test step logs a line) has stalled, as XCTest can in teardown: the
# run saves what its xcodebuild, test runner and app were doing (their
# processes and stacks) in `$OUT/<pass>-<class>.stall.txt`, stops it and fails.
#
# Needs: Xcode with an iOS Simulator runtime, xcodegen, rustup's
# aarch64-apple-ios and aarch64-apple-ios-sim targets (see README.md).

set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
CORE=$HERE/../core
# Each run's own, so runs side by side don't empty each other's.
OUT=${OUT:-/tmp/hal-ios-smoke-$$}
# HAL_IOS_DEVICE: another template, for a runtime or device type of its own.
# Never a device you use: runs clone it, and the tests reset the app.
DEVICE_NAME=${HAL_IOS_DEVICE:-hal-ios-smoke}
DERIVED=$HERE/build/DerivedData
# The full suite's classes, longest first (DesignShotsUITests is the
# screenshot pass, run with --shots).
ALL_CLASSES="ThreadUITests SettingsUITests PluginViewsUITests HalUITests ArchiveUITests ProjectlessUITests CodeBlocksUITests HalTests"

usage() {
  echo "usage: $0 [--only <Class>[,<Class>…]] [--shots <dir>] [--dark-full]" >&2
  echo "  classes: $ALL_CLASSES DesignShotsUITests" >&2
  exit 2
}

SHOTS=""
ONLY=""
DARK_FULL=false
while [ $# -gt 0 ]; do
  case "$1" in
    --shots)
      [ -n "${2:-}" ] || usage
      SHOTS=$(mkdir -p "$2" && cd "$2" && pwd)
      shift 2
      ;;
    --only)
      [ -n "${2:-}" ] || usage
      ONLY=$(echo "$2" | tr ',' ' ')
      shift 2
      ;;
    --dark-full) DARK_FULL=true; shift ;;
    *) usage ;;
  esac
done
for class in $ONLY; do
  case " $ALL_CLASSES DesignShotsUITests " in
    *" $class "*) ;;
    *) echo "no test class $class" >&2; usage ;;
  esac
done

# Whether a class runs: every one of the full suite's, unless --only names some.
runs() {
  if [ -z "$ONLY" ]; then
    case " $ALL_CLASSES " in *" $1 "*) return 0 ;; esac
    return 1
  fi
  case " $ONLY " in *" $1 "*) return 0 ;; esac
  return 1
}

# The passes: the full suite (or --only's classes) in light, again in dark
# with --dark-full; with --shots, the design shots in both.
light="" dark=""
for class in $ALL_CLASSES; do
  runs "$class" || continue
  light="$light $class"
  if $DARK_FULL && [ "$class" != HalTests ]; then dark="$dark $class"; fi
done
if [ -n "$SHOTS" ] && { [ -z "$ONLY" ] || runs DesignShotsUITests; }; then
  light="$light DesignShotsUITests"
  dark="$dark DesignShotsUITests"
elif runs DesignShotsUITests; then
  echo "DesignShotsUITests saves screenshots: give it --shots <dir>" >&2
  exit 2
fi

count() { set -- $1; echo $#; }
# Workers: a quarter of the cores, 2 to 3, and no more than a pass has
# classes. Each is a booted Simulator (hundreds of processes, about 1.5 GB).
# Three is as fast as more: ThreadUITests alone takes as long as the rest on
# two devices, and a fourth only loads the machine (the app then stalls
# for minutes at a time and tests time out).
if [ -n "${HAL_IOS_WORKERS:-}" ]; then
  case "$HAL_IOS_WORKERS" in
    *[!0-9]* | 0*) echo "HAL_IOS_WORKERS must be a positive number, not $HAL_IOS_WORKERS" >&2; exit 2 ;;
  esac
  workers=$HAL_IOS_WORKERS
else
  workers=$(( $(sysctl -n hw.ncpu) / 4 ))
  [ "$workers" -lt 2 ] && workers=2
  [ "$workers" -gt 3 ] && workers=3
fi
most=$(count "$light")
[ "$(count "$dark")" -gt "$most" ] && most=$(count "$dark")
[ "$workers" -gt "$most" ] && workers=$most
[ "$workers" -ge 1 ] || workers=1

# It's emptied: only ever a folder of its own under /tmp, not the runs'
# state (below).
STATE_DIR=/tmp/hal-ios-smoke-runs
case "$OUT" in
  /tmp/[!/]*|/private/tmp/[!/]*) ;;
  *) echo "OUT must be a folder under /tmp, not $OUT" >&2; exit 2 ;;
esac
case "$OUT" in
  *..* | */ | */./* | */. | */hal-ios-smoke-runs | */hal-ios-smoke-runs/*)
    echo "OUT must be a plain folder of its own under /tmp, not $OUT" >&2; exit 2 ;;
esac
# The screenshots outlive the run: not in the folder it empties.
if [ -n "$SHOTS" ]; then
  case "$(python3 -c 'import os, sys; s, o = map(os.path.realpath, sys.argv[1:]); print("in" if s == o or s.startswith(o + "/") else "out")' "$SHOTS" "$OUT")" in
    in) echo "--shots must be outside OUT ($OUT): it gets emptied" >&2; exit 2 ;;
  esac
fi
rm -rf "$OUT"
mkdir -p "$OUT"
echo "== logs: $OUT"

RUN_NAME="$DEVICE_NAME-run-$$"
# What this run has going, for the next run to clean up if this one is
# killed outright (SIGKILL): a folder per run, holding `devices` (the name
# prefix of its devices) and an empty file per process still running,
# `<kind>.<pid>` (kind: lane, build, xcodebuild, host), removed once it ends.
STATE=$STATE_DIR/$$
mkdir -p "$STATE_DIR"
# Runs killed before they could clean up, from any worktree: their devices
# deleted, their processes stopped (only if a pid is still that kind of
# process, not one that took over the number since). Two runs may sweep the
# same folder at once: whatever's gone is done.
python3 - "$STATE_DIR" <<'PY'
import json, os, shutil, subprocess, sys, time
folder = sys.argv[1]
# ps in the C locale: its dates in English, as strptime reads them.
C = dict(os.environ, LC_ALL="C")

def started_by(pid, written):
    """Whether process `pid` started no later than its entry was written
    (`ps` gives whole seconds), so it isn't one that took the number since."""
    out = subprocess.run(["ps", "-p", pid, "-o", "lstart="], capture_output=True, text=True, env=C).stdout.strip()
    try:
        start = time.mktime(time.strptime(out, "%a %b %d %H:%M:%S %Y"))
    except ValueError:
        return False
    return start <= written

# What each kind of process is (a build step: build-core.sh, sh -c, xcodebuild
# or simctl's bootstatus).
COMM = {"lane": {"bash"}, "build": {"bash", "sh", "xcodebuild", "xcrun", "simctl"},
        "xcodebuild": {"xcodebuild"}, "host": {"fake-host"}}
try:
    names = os.listdir(folder)
except OSError:
    names = []
for name in names:
    path = os.path.join(folder, name)
    # A plain file is an older state format's: nothing reads it, and it
    # would keep a new run with that pid from making its folder.
    if not os.path.isdir(path):
        try:
            os.remove(path)
        except OSError:
            pass
        continue
    try:
        os.kill(int(name), 0)
        continue  # still running (or not ours to judge)
    except ProcessLookupError:
        pass
    except (ValueError, PermissionError):
        continue
    try:
        entries = os.listdir(path)
    except OSError:
        continue
    # Processes first, so nothing starts another test on a device going away.
    for entry in sorted(entries, key=lambda e: e != "devices" and not e.startswith("lane.")):
        kind, _, pid = entry.partition(".")
        if kind in COMM and pid.isdigit():
            comm = subprocess.run(["ps", "-p", pid, "-o", "comm="], capture_output=True, text=True, env=C).stdout.strip()
            try:
                written = os.stat(os.path.join(path, entry)).st_mtime
            except OSError:
                continue
            if os.path.basename(comm) in COMM[kind] and started_by(pid, written):
                print(f"stopping a killed run's {kind} {pid} ({os.path.basename(comm)})")
                subprocess.run(["kill", pid], capture_output=True)
    try:
        prefix = open(os.path.join(path, "devices")).read().strip()
    except OSError:
        prefix = ""
    if prefix:
        try:
            out = subprocess.run(["xcrun", "simctl", "list", "devices", "-j"], capture_output=True, text=True).stdout
            listed = [d for ds in json.loads(out)["devices"].values() for d in ds]
        except (ValueError, KeyError):
            listed = []
        for d in listed:
            if d.get("name", "").startswith(prefix):
                print(f"deleting a killed run's device {d['name']}")
                subprocess.run(["xcrun", "simctl", "shutdown", d["udid"]], capture_output=True)
                subprocess.run(["xcrun", "simctl", "delete", d["udid"]], capture_output=True)
    shutil.rmtree(path, ignore_errors=True)
PY
mkdir -p "$STATE"
echo "$RUN_NAME-" > "$STATE/devices"
# Note a running process ($2) of kind $1; `ended` forgets it.
started() { : > "$STATE/$1.$2"; }
ended() { rm -f "$STATE/$1.$2"; }
devices=()
host_pids=""
lane_pids=""
cleanup() {
  local status=$?
  trap - EXIT INT TERM
  local entry udid
  # Only what's still running: a pid whose process ended may belong to
  # another process by now.
  for entry in "$STATE"/lane.* "$STATE"/build.* "$STATE"/xcodebuild.*; do
    [ -e "$entry" ] && kill "${entry##*.}" 2>/dev/null || true
  done
  stop_hosts
  # By name, so a clone made as the signal came is caught too, and all at
  # once: a killed run may get only a few seconds for this.
  for udid in $(run_devices "$RUN_NAME-"); do
    (
      xcrun simctl shutdown "$udid" >/dev/null 2>&1 || true
      xcrun simctl delete "$udid" >/dev/null 2>&1 || true
    ) &
  done
  wait
  rm -rf "$STATE"
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# The devices whose names start with $1.
run_devices() {
  xcrun simctl list devices -j 2>/dev/null | python3 -c '
import json, sys
for devices in json.load(sys.stdin)["devices"].values():
    for d in devices:
        if d["name"].startswith(sys.argv[1]): print(d["udid"])
' "$1" || true
}

fail() {
  echo "FAIL: $*  (logs: $OUT)" >&2
  exit 1
}

stop_hosts() {
  local pid
  for pid in $host_pids; do
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    ended host "$pid"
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
  started host "$pid"
  link=""
  for _ in $(seq 1 50); do
    link=$(sed -n 's/^pairing link: //p' "$log")
    [ -n "$link" ] && return
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.2
  done
  fail "the fake host $name didn't start"
}

# Whether the app reached the fake host logging to $OUT/$1.log.
reached() {
  grep -q 'conn [0-9]*: open' "$OUT/$1.log" || fail "the app never reached $2"
}

device_field() {
  xcrun simctl list devices -j | python3 -c '
import json, sys
key, value, field = sys.argv[1:4]
for devices in json.load(sys.stdin)["devices"].values():
    for d in devices:
        if d[key] == value and d["isAvailable"]:
            print(d[field]); sys.exit()
' "$@"
}

echo "== the Simulator devices ($workers)"
template=$(device_field name "$DEVICE_NAME" udid)
if [ -z "$template" ]; then
  runtime=$(xcrun simctl list runtimes -j | python3 -c '
import json, re, sys
ios = [r for r in json.load(sys.stdin)["runtimes"]
       if r["isAvailable"] and re.fullmatch(r"com\.apple\.CoreSimulator\.SimRuntime\.iOS-[0-9-]+", r["identifier"])]
ios.sort(key=lambda r: [int(p) for p in r["version"].split(".")])
print(ios[-1]["identifier"] if ios else "")
')
  [ -n "$runtime" ] || fail "no iOS Simulator runtime is installed"
  for type in iPhone-17-Pro iPhone-18-Pro iPhone-16-Pro; do
    template=$(xcrun simctl create "$DEVICE_NAME" "com.apple.CoreSimulator.SimDeviceType.$type" "$runtime" 2>/dev/null) && break
  done
  [ -n "$template" ] || fail "couldn't create the $DEVICE_NAME device on $runtime"
  echo "created the template $DEVICE_NAME ($template)"
fi
# Only a shut-down device can be cloned. A booted one is another run's
# (an older smoke test tested on it): leave it be.
state=$(device_field udid "$template" state)
[ "$state" = Shutdown ] \
  || fail "$DEVICE_NAME is $state: is another run on it? (HAL_IOS_DEVICE picks another)"
# Clones must start without the app: uninstalling it from a clone that has
# just booted doesn't reset what iOS allowed it (notifications), so
# SettingsUITests would get no prompt. An older smoke test installed it on
# the template: erase that.
data=$(device_field udid "$template" dataPath)
if [ -n "$data" ] && [ -n "$(find "$data/Containers/Bundle/Application" -maxdepth 2 -name Hal.app 2>/dev/null)" ]; then
  # Never a device someone uses: only the smoke test's own are erased.
  case "$DEVICE_NAME" in
    hal-*) ;;
    *) fail "$DEVICE_NAME has the app on it, so its clones would keep its permissions; erase it yourself (xcrun simctl erase $template), or use a template named hal-…" ;;
  esac
  echo "erasing $DEVICE_NAME: it has the app on it"
  xcrun simctl erase "$template" || fail "couldn't erase $DEVICE_NAME"
fi
boot_pids=""
for n in $(seq 1 "$workers"); do
  udid=$(xcrun simctl clone "$template" "$RUN_NAME-$n") || fail "couldn't clone $DEVICE_NAME"
  devices+=("$udid")
  # Headless: `simctl boot` starts the device without the Simulator app.
  # They boot while the app builds.
  xcrun simctl boot "$udid" > "$OUT/boot-$n.log" 2>&1 &
  boot_pids="$boot_pids $!"
done

# Run "$@" in the background and wait for it: a signal is handled at once
# (bash holds traps until a foreground command returns, and the devices are
# already booting), and cleanup stops it.
step() {
  "$@" &
  local pid=$! status=0
  started build "$pid"
  wait "$pid" || status=$?
  ended build "$pid"
  return $status
}

echo "== building the core, the fake host and the app"
# The Debug app's core, as the Xcode build that follows picks.
step "$HERE/build-core.sh" --debug || fail "the core didn't build"
step sh -c 'cd "$1" && cargo build -q -p fake-host' sh "$CORE" || fail "the fake host didn't build"
target_dir=$(cd "$CORE" && cargo metadata --format-version 1 --no-deps \
  | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
fake_host=$target_dir/debug/fake-host
[ -x "$fake_host" ] || fail "no fake host at $fake_host"
step sh -c 'cd "$1" && xcodegen generate --quiet' sh "$HERE" || fail "xcodegen failed"
step xcodebuild -project "$HERE/Hal.xcodeproj" -scheme Hal -derivedDataPath "$DERIVED" \
  -destination 'generic/platform=iOS Simulator' build-for-testing > "$OUT/build.log" 2>&1 \
  || { tail -30 "$OUT/build.log" >&2; fail "the build failed"; }

# Each device booted, within a few minutes.
n=0
for pid in $boot_pids; do
  n=$((n + 1))
  wait "$pid" || { cat "$OUT/boot-$n.log" >&2; fail "$RUN_NAME-$n didn't boot"; }
  xcrun simctl bootstatus "${devices[$((n - 1))]}" -b > "$OUT/bootstatus-$n.log" 2>&1 &
  pid=$!
  started build "$pid"
  for _ in $(seq 1 300); do kill -0 "$pid" 2>/dev/null || break; sleep 1; done
  if kill -0 "$pid" 2>/dev/null; then
    kill "$pid" 2>/dev/null || true
    fail "$RUN_NAME-$n didn't finish booting in 5 minutes"
  fi
  wait "$pid" || { cat "$OUT/bootstatus-$n.log" >&2; fail "$RUN_NAME-$n didn't boot"; }
  ended build "$pid"
done

# About how long a class takes, in seconds, to share them out evenly.
weight() {
  case "$1" in
    ThreadUITests) echo 150 ;;
    SettingsUITests) echo 100 ;;
    PluginViewsUITests | HalUITests) echo 60 ;;
    ArchiveUITests) echo 40 ;;
    ProjectlessUITests) echo 30 ;;
    CodeBlocksUITests) echo 20 ;;
    DesignShotsUITests) echo 40 ;;
    *) echo 5 ;;
  esac
}

# Run class $3 on device $2 in pass $1, logging to $OUT/$1-$3.log and
# noting how long xcodebuild took in $OUT/$1-$3.time.
run_class() {
  local pass=$1 udid=$2 class=$3 started=$SECONDS only
  if [ "$class" = HalTests ]; then only=HalTests; else only="HalUITests/$class"; fi
  local status=0
  xcodebuild -project "$HERE/Hal.xcodeproj" -scheme Hal -derivedDataPath "$DERIVED" \
    -destination "id=$udid" -resultBundlePath "$OUT/$pass-$class.xcresult" \
    -only-testing:"$only" test-without-building > "$OUT/$pass-$class.log" 2>&1 &
  local pid=$!
  started xcodebuild "$pid"
  local stalled=0
  watch_progress "$pid" "$OUT/$pass-$class.log" "$OUT/$pass-$class.stall.txt" "$udid" || stalled=1
  wait "$pid" || status=$?
  [ "$stalled" -eq 0 ] || status=1
  ended xcodebuild "$pid"
  echo $((SECONDS - started)) > "$OUT/$pass-$class.time"
  return $status
}

# XCTest can stop making progress (a runner stuck in teardown, #444) and
# xcodebuild then waits forever. Every step of a UI test logs a line, so a
# log that hasn't grown in $STALL_SECONDS means a stall: save what the
# device's test processes are doing in $3, stop xcodebuild $1 and fail.
STALL_SECONDS=${HAL_IOS_STALL_SECONDS:-480}
watch_progress() {
  local pid=$1 log=$2 report=$3 udid=$4 size last=-1 quiet=0
  while kill -0 "$pid" 2>/dev/null; do
    sleep 10
    size=$(wc -c < "$log" 2>/dev/null || echo 0)
    if [ "$size" -ne "$last" ]; then
      last=$size quiet=0
      continue
    fi
    quiet=$((quiet + 10))
    [ "$quiet" -ge "$STALL_SECONDS" ] || continue
    stall_report "$pid" "$log" "$udid" > "$report" 2>&1
    # xcodebuild waits for a stuck runner after SIGTERM: a minute, then KILL.
    kill "$pid" 2>/dev/null || true
    local _
    for _ in $(seq 1 60); do kill -0 "$pid" 2>/dev/null || break; sleep 1; done
    kill -9 "$pid" 2>/dev/null || true
    echo "STALL: no progress for ${STALL_SECONDS}s in $(basename "$log"); what was running: $report" >&2
    tail -5 "$log" >&2
    return 1
  done
  return 0
}

# What xcodebuild $1 and the test processes on device $3 are doing.
stall_report() {
  local pid=$1 log=$2 udid=$3 p
  echo "== the log's last lines ($log)"
  tail -40 "$log"
  echo "== processes"
  # xcodebuild's own, and the device's (their paths hold its udid).
  ps -axo pid=,ppid=,etime=,stat=,command= \
    | awk -v pid="$pid" -v udid="$udid" '($1 == pid || $2 == pid || index($0, udid)) && !/awk/' \
    | grep -E 'xcodebuild|Runner|xctest|Hal\.app|testmanagerd' || true
  # Stacks of the test runner and the app: what holds them.
  for p in $(ps -axo pid=,command= | awk -v udid="$udid" 'index($0, udid) && /Runner|Hal\.app\/Hal/ && !/awk/ { print $1 }'); do
    echo "== sample $p"
    sample "$p" 3 2>&1 | head -200 || true
  done
}

# One pass: the classes in $2 in the appearance $1, against fresh fake
# hosts, shared out over the devices.
run_pass() {
  local pass=$1 classes=$2 started=$SECONDS udid class n
  for udid in "${devices[@]}"; do
    xcrun simctl ui "$udid" appearance "$pass"
    # A fresh install: iOS asks for notifications again, and the icon is the
    # original (the tests reset the rest).
    xcrun simctl uninstall "$udid" com.halicarnassus.ios >/dev/null 2>&1 || true
  done
  # Pairing codes are used once: each class pairs with fake hosts of its own.
  local first="" second="" third="" fourth="" fifth="" sixth="" seventh="" eighth="" ninth=""
  case " $classes " in *" HalUITests "*)
    start_host fake-host "Fake Mac"; first=$link
    # Enough projects for the drawer to scroll.
    start_host fake-host-2 "Studio Mac" --extra-projects 14; second=$link ;;
  esac
  case " $classes " in *" PluginViewsUITests "*)
    start_host fake-host-3 "Plugin Mac"; third=$link ;;
  esac
  case " $classes " in *" ThreadUITests "*)
    # Replies stream slowly, and t-backoff's hold before their final chunk
    # until the test releases or stops them.
    start_host fake-host-4 "Thread Mac" --chunk-ms 800 --hold-thread t-backoff; fourth=$link ;;
  esac
  case " $classes " in *" SettingsUITests "*)
    # A reply that ends while the app's away: t-dark's hold before their
    # final chunk until the test, with the app in the background, releases them.
    start_host fake-host-5 "Settings Mac" --chunk-ms 300 --hold-thread t-dark; fifth=$link ;;
  esac
  case " $classes " in *" DesignShotsUITests "*)
    # t-backoff's replies hold, so the handover question's refusal (a busy thread) can be shot.
    start_host fake-host-6 "Design Mac" --hold-thread t-backoff; sixth=$link ;;
  esac
  case " $classes " in *" ArchiveUITests "*)
    start_host fake-host-7 "Archive Mac"; seventh=$link ;;
  esac
  case " $classes " in *" ProjectlessUITests "*)
    start_host fake-host-8 "Chat Mac" --no-projects; eighth=$link ;;
  esac
  case " $classes " in *" CodeBlocksUITests "*)
    start_host fake-host-9 "Code Mac"; ninth=$link ;;
  esac
  export TEST_RUNNER_HAL_PAIR_LINK="$first" TEST_RUNNER_HAL_PAIR_LINK_2="$second" \
    TEST_RUNNER_HAL_PAIR_LINK_3="$third" TEST_RUNNER_HAL_PAIR_LINK_4="$fourth" \
    TEST_RUNNER_HAL_PAIR_LINK_5="$fifth" TEST_RUNNER_HAL_PAIR_LINK_6="$sixth" \
    TEST_RUNNER_HAL_PAIR_LINK_7="$seventh" TEST_RUNNER_HAL_PAIR_LINK_8="$eighth" \
    TEST_RUNNER_HAL_PAIR_LINK_9="$ninth" \
    TEST_RUNNER_HAL_SHOT_DIR="$SHOTS" TEST_RUNNER_HAL_SHOT_TAG="$pass" \
    TEST_RUNNER_HAL_DESIGN_SHOTS="${SHOTS:+$SHOTS/screens}" TEST_RUNNER_HAL_DESIGN_TAG="$pass"
  [ -n "$SHOTS" ] && mkdir -p "$SHOTS/screens"

  # Longest first, each to the device with the least to do so far.
  local lanes=() loads=() best
  for n in "${!devices[@]}"; do lanes[$n]=""; loads[$n]=0; done
  for class in $classes; do
    best=0
    for n in "${!devices[@]}"; do
      [ "${loads[$n]}" -lt "${loads[$best]}" ] && best=$n
    done
    lanes[$best]="${lanes[$best]} $class"
    loads[$best]=$(( loads[best] + $(weight "$class") ))
  done
  echo "== $pass:$(for n in "${!devices[@]}"; do [ -n "${lanes[$n]}" ] && printf ' [%s ]' "${lanes[$n]}"; done)"
  lane_pids=""
  for n in "${!devices[@]}"; do
    [ -n "${lanes[$n]}" ] || continue
    (
      for class in ${lanes[$n]}; do
        # Not after the run itself was killed outright.
        kill -0 $$ 2>/dev/null || exit 1
        run_class "$pass" "${devices[$n]}" "$class" || exit 1
      done
    ) &
    lane_pids="$lane_pids $!"
    started lane "$!"
  done
  local failed=false pid
  for pid in $lane_pids; do
    wait "$pid" || failed=true
    ended lane "$pid"
  done
  lane_pids=""
  if $failed; then
    for class in $classes; do
      grep -E 'error: -\[|\]. failed \(' "$OUT/$pass-$class.log" 2>/dev/null | head -10 >&2 || true
    done
    fail "the tests failed ($pass)"
  fi

  # Each class: the time its tests took and xcodebuild's in all; then the pass.
  for class in $classes; do
    python3 - "$OUT/$pass-$class.log" "$class" "$(cat "$OUT/$pass-$class.time")" <<'PY'
import re, sys
log, name, wall = sys.argv[1:4]
tests = took = 0
for line in open(log, errors="replace"):
    m = re.search(r"Test Case '-\[\S+ \S+\]' (passed|failed|skipped) \(([0-9.]+) seconds\)", line)
    if m:
        tests += 1
        took += float(m.group(2))
print(f"   {name}: {tests} tests in {took:.1f}s ({wall}s with xcodebuild)")
PY
  done
  echo "   $pass pass: $((SECONDS - started))s"

  [ -n "$first" ] && reached fake-host "the first fake host"
  [ -n "$second" ] && reached fake-host-2 "the second fake host"
  [ -n "$third" ] && reached fake-host-3 "the plugin views' fake host"
  [ -n "$fifth" ] && reached fake-host-5 "the Settings fake host"
  [ -n "$sixth" ] && reached fake-host-6 "the design shots' fake host"
  [ -n "$seventh" ] && reached fake-host-7 "the archive's fake host"
  [ -n "$eighth" ] && reached fake-host-8 "the projectless fake host"
  [ -n "$ninth" ] && reached fake-host-9 "the code blocks' fake host"
  if [ -n "$fourth" ]; then
    reached fake-host-4 "the conversation's fake host"
    # Read further back once, not all the way to the start in a chain.
    local earlier
    earlier=$(grep -c 'EarlierItems' "$OUT/fake-host-4.log" || true)
    [ "$earlier" -ge 1 ] && [ "$earlier" -le 2 ] || fail "read further back $earlier times (expected 1 or 2)"
  fi
  stop_hosts
}

[ -z "${light// /}" ] || run_pass light "$light"
[ -z "${dark// /}" ] || run_pass dark "$dark"
[ -z "$SHOTS" ] || echo "screenshots: $SHOTS"

[ -n "${KEEP_LOGS:-}" ] || rm -rf "$OUT"
echo PASS
