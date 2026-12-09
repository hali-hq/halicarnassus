#!/usr/bin/env bash
# An end-to-end smoke test of the Android app on an emulator, against the
# fake host (mobile/core/fake-host): fend off fake Macs that break the rules,
# pair, open a project's hub (its threads, its panels in the floating tab
# bar), open New thread, send, send while the Mac is unreachable, stop, slide
# the conversation away to its hub and back, keep a thread's draft and a new
# thread's draft while checking Tasks and across a restart, pair a second Mac
# and talk to it, and unpair. Each step checks what the
# screen shows and that the app is still running, so a crash on any screen
# fails it.
#
#   mobile/android/smoke-test.sh            # boots the AVD below on port 5580
#   AVD=my-avd mobile/android/smoke-test.sh
#   ANDROID_SERIAL=emulator-5554 mobile/android/smoke-test.sh   # a running emulator
#
# It only ever talks to an emulator (it clears the app's data and pairs it
# with a test host): every adb call goes to ANDROID_SERIAL, and a running
# device is used only if it's an emulator. The AVD it boots is read-only, so
# nothing it does stays in the image.
#
# Needs: an AVD (default hal-test), ANDROID_HOME, JAVA_HOME. Builds the debug
# APK and the fake host first. Leaves no emulator or fake host running that it
# started, and removes what it wrote. Screenshots of failures go to $OUT
# (default /tmp/hal-smoke).

set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
CORE=$HERE/../core
AVD=${AVD:-hal-test}
OUT=${OUT:-/tmp/hal-smoke}
PORT=${PORT:-7841}
EMULATOR_PORT=${EMULATOR_PORT:-5580}
APP=com.halicarnassus.android
export ANDROID_HOME=${ANDROID_HOME:-/opt/homebrew/share/android-commandlinetools}
export JAVA_HOME=${JAVA_HOME:-/opt/homebrew/opt/openjdk@21}
export PATH=$ANDROID_HOME/platform-tools:$PATH
mkdir -p "$OUT"
rm -f "$OUT/failure.png" "$OUT/crash.txt"

emulator_pid=""
host_pid=""
bad_pid=""
second_pid=""
cleanup() {
  if [ -n "$second_pid" ]; then
    kill "$second_pid" 2>/dev/null || true
  fi
  if [ -n "$bad_pid" ]; then
    kill "$bad_pid" 2>/dev/null || true
  fi
  if [ -n "$host_pid" ]; then
    kill -CONT "$host_pid" 2>/dev/null || true
    kill "$host_pid" 2>/dev/null || true
  fi
  adb shell rm -f /sdcard/ui.xml >/dev/null 2>&1 || true
  rm -f "$OUT/fake-host.log" "$OUT/bad-host.log" "$OUT/second-host.log" "$OUT/emulator.log"
  if [ -n "$emulator_pid" ]; then
    adb emu kill >/dev/null 2>&1 || true
    for _ in $(seq 1 20); do kill -0 "$emulator_pid" 2>/dev/null || break; sleep 1; done
    kill "$emulator_pid" 2>/dev/null || true
  fi
}
trap cleanup EXIT

fail() {
  adb exec-out screencap -p > "$OUT/failure.png" 2>/dev/null || true
  adb logcat -d -s AndroidRuntime:E | tail -30 > "$OUT/crash.txt" 2>/dev/null || true
  echo "FAIL: $*  (screenshot: $OUT/failure.png, log: $OUT/crash.txt)" >&2
  exit 1
}

# The views on screen as `text|left top right bottom` lines.
views() {
  adb shell uiautomator dump /sdcard/ui.xml >/dev/null 2>&1
  adb shell cat /sdcard/ui.xml | tr '>' '\n' \
    | sed -nE 's/.*(text|content-desc)="([^"]+)".*bounds="\[([0-9]+),([0-9]+)\]\[([0-9]+),([0-9]+)\]".*/\2|\3 \4 \5 \6/p'
}

# Wait up to $2 seconds (default 10) for a view whose text matches $1 (an ERE).
wait_for() {
  local pattern=$1 seconds=${2:-10}
  local screen
  for _ in $(seq 1 "$seconds"); do
    alive
    screen=$(views)
    grep -qiE "^($pattern)\|" <<< "$screen" && return 0
    dismiss_not_responding "$screen"
    sleep 1
  done
  fail "no view matching '$pattern'"
}

tap() {
  local line
  line=$(views | grep -E "^($1)\|" | head -1) || true
  [ -n "$line" ] || fail "nothing to tap matching '$1'"
  read -r l t r b <<< "${line#*|}"
  adb shell input tap $(((l + r) / 2)) $(((t + b) / 2))
}

# Answer "Wait" to a system "isn't responding" dialog in screen $1 (views).
dismiss_not_responding() {
  local line
  grep -qiE "isn.t responding\|" <<< "$1" || return 0
  line=$(grep -E '^Wait\|' <<< "$1" | head -1) || true
  [ -n "$line" ] || return 0
  read -r l t r b <<< "${line#*|}"
  adb shell input tap $(((l + r) / 2)) $(((t + b) / 2))
}

# Tap a view matching $1 as soon as it shows, within $2 seconds (default
# 10): one screen read, for buttons that may not stay (Stop).
tap_when() {
  local pattern=$1 seconds=${2:-10} line
  for _ in $(seq 1 "$seconds"); do
    line=$(views | grep -E "^($pattern)\|" | head -1) || true
    if [ -n "$line" ]; then
      read -r l t r b <<< "${line#*|}"
      adb shell input tap $(((l + r) / 2)) $(((t + b) / 2))
      return 0
    fi
    sleep 0.5
  done
  fail "nothing to tap matching '$pattern'"
}

# The app is running (allowing a few seconds for it to start).
alive() {
  for _ in 1 2 3 4 5; do
    adb shell pidof "$APP" >/dev/null && return 0
    sleep 1
  done
  fail "the app isn't running (crashed?)"
}

type_text() { adb shell input text "$(printf '%s' "$1" | sed 's/ /%s/g')"; }

# Wait up to $2 seconds (default 10) for a view whose own text (not its
# description: a text field's is its placeholder) is exactly $1.
wait_text() {
  local text=$1 seconds=${2:-10}
  for _ in $(seq 1 "$seconds"); do
    alive
    adb shell uiautomator dump /sdcard/ui.xml >/dev/null 2>&1
    adb shell cat /sdcard/ui.xml | grep -qiF "text=\"$text\"" && return 0
    sleep 1
  done
  fail "no text '$text'"
}

# Wait up to $2 seconds (default 5) for no view to match $1 (an ERE).
wait_gone() {
  local pattern=$1 seconds=${2:-5}
  for _ in $(seq 1 "$seconds"); do
    alive
    views | grep -qiE "^($pattern)\|" || return 0
    sleep 1
  done
  fail "a view matching '$pattern' is still there"
}

# Swipe right across the middle of the screen.
swipe_right() {
  local size width height
  size=$(adb shell wm size | sed -nE 's/.*: ([0-9]+)x([0-9]+).*/\1 \2/p' | tail -1)
  read -r width height <<< "$size"
  adb shell input swipe $((width / 8)) $((height / 2)) $((width * 7 / 8)) $((height / 2)) 250
}

# Swipe left across the middle of the screen.
swipe_left() {
  local size width height
  size=$(adb shell wm size | sed -nE 's/.*: ([0-9]+)x([0-9]+).*/\1 \2/p' | tail -1)
  read -r width height <<< "$size"
  adb shell input swipe $((width * 7 / 8)) $((height / 2)) $((width / 8)) $((height / 2)) 250
}

# Put the keyboard away, if it's up (Back would otherwise leave the screen).
hide_keyboard() {
  if adb shell dumpsys input_method | grep -q 'mInputShown=true'; then
    adb shell input keyevent KEYCODE_BACK
    sleep 1
  fi
}

echo "== build"
(cd "$HERE" && ./gradlew assembleDebug -q --console=plain)
(cd "$CORE" && cargo build -q -p fake-host)

echo "== device"
if [ -z "${ANDROID_SERIAL:-}" ]; then
  export ANDROID_SERIAL=emulator-$EMULATOR_PORT
  if ! adb get-state >/dev/null 2>&1; then
    "$ANDROID_HOME/emulator/emulator" -avd "$AVD" -port "$EMULATOR_PORT" -read-only \
      -no-window -no-audio -no-boot-anim -gpu swiftshader_indirect -no-snapshot \
      > "$OUT/emulator.log" 2>&1 &
    emulator_pid=$!
  fi
fi
timeout 300 adb wait-for-device shell 'while [ -z "$(getprop sys.boot_completed)" ]; do sleep 2; done'
# Never a phone: this clears the app's data.
[ "$(adb shell getprop ro.kernel.qemu | tr -d '\r')" = 1 ] || fail "$ANDROID_SERIAL isn't an emulator"
# A cold-booted emulator's System UI can be slow to answer, and its "isn't
# responding" dialog would cover the app. (Crashes are found by pid, not dialogs.)
adb shell settings put global hide_error_dialogs 1
adb install -r "$HERE/app/build/outputs/apk/debug/app-debug.apk" >/dev/null
adb shell pm clear "$APP" >/dev/null
adb logcat -c

echo "== fake host"
# Slow streaming (a turn lasts seconds), so Stop can be caught.
"$CORE/target/debug/fake-host" --port "$PORT" --lan "10.0.2.2:$PORT" --chunk-ms 400 > "$OUT/fake-host.log" 2>&1 &
host_pid=$!
pairing=""
for _ in $(seq 1 20); do
  pairing=$(sed -n 's/^pairing link: //p' "$OUT/fake-host.log")
  [ -n "$pairing" ] && break
  sleep 0.5
done
[ -n "$pairing" ] || fail "the fake host printed no pairing text"

# Pair with a fake host started with `--misbehave $1` on a port of its own,
# as something on the local network pretending to be the Mac might: the app
# must stay up, show its own words matching $2 (never the host's), and go
# back to the pair screen.
misbehaving() {
  local how=$1 expect=$2 bad_port=$((PORT + 1)) link=""
  "$CORE/target/debug/fake-host" --port "$bad_port" --lan "10.0.2.2:$bad_port" --misbehave "$how" \
    > "$OUT/bad-host.log" 2>&1 &
  bad_pid=$!
  for _ in $(seq 1 20); do
    link=$(sed -n 's/^pairing link: //p' "$OUT/bad-host.log")
    [ -n "$link" ] && break
    sleep 0.5
  done
  [ -n "$link" ] || fail "the $how host printed no pairing text"
  wait_for "Or paste the pairing code"
  tap "Or paste the pairing code"
  type_text "$link"
  adb shell input keyevent KEYCODE_ENTER
  wait_for "$expect" 30
  grep -q "misbehaved" "$OUT/bad-host.log" || fail "the $how host never got to misbehave"
  views | grep -qi "evil.example" && fail "the app showed a refusal's own words"
  alive
  if [ "$how" = pings ]; then
    for _ in $(seq 1 15); do grep -q "the app hung up" "$OUT/bad-host.log" && break; sleep 1; done
    grep -o "[0-9]* pings; the app hung up" "$OUT/bad-host.log" | head -1 \
      || fail "the app kept taking pings"
  fi
  if [ "$how" = huge ]; then
    # It hung up on the header, rather than reading the gigabyte after it.
    for _ in $(seq 1 15); do grep -q "hung up after" "$OUT/bad-host.log" && break; sleep 1; done
    grep -o "hung up after [0-9]* KiB" "$OUT/bad-host.log" || fail "the app kept reading a 1 GiB frame"
  fi
  tap "Cancel|Scan a new code"
  kill "$bad_pid" 2>/dev/null || true
  wait "$bad_pid" 2>/dev/null || true
  bad_pid=""
}

echo "== fake Macs"
adb shell am start -n "$APP/.MainActivity" >/dev/null
misbehaving huge "The computer sent more than this app accepts"
misbehaving deflate "The computer offered compression.*"
misbehaving redirect "The computer answered with HTTP 302.*"
misbehaving refusal "The computer has no pairing code on offer.*"
misbehaving pings "What answered keeps pinging.*"

echo "== pair"
adb shell am start -n "$APP/.MainActivity" >/dev/null
wait_for "Or paste the pairing code"
tap "Or paste the pairing code"
type_text "$pairing"
adb shell input keyevent KEYCODE_ENTER
wait_for "Codes match"
tap "Codes match"
# The Projects drawer opens on the new Mac: threads waiting on the user, then its projects.
wait_for "halicarnassus" 15
wait_for "Fake Mac"
wait_for "NEEDS INPUT.*" 10
wait_for "Pick an auth method"
grep -q 'pairing code on the Mac' "$OUT/fake-host.log" || fail "the Mac never saw the pairing"

# Opens project $1's hub from the Projects screen (sliding a conversation
# away to its hub and returning to Projects first, if need be).
open_project() {
  if views | grep -qE '^Back to project\|'; then
    tap "Back to project"
    wait_for "Back to projects" 5
  fi
  if ! views | grep -qE '^Settings\|'; then
    tap "Back to projects"
    wait_for "Settings" 5
  fi
  tap "$1"
  wait_for "Search threads…" 10
}

echo "== project hub"
open_project halicarnassus
wait_for "Fix the reconnect backoff"
views | grep -qE '^Settings\|' && fail "the drawer still shows over the hub"
# Its panels are tabs in the floating bar: Threads and three more fit.
wait_for "Tasks" 10
wait_for "Notes"
wait_for "Files"
views | grep -qE '^More\|' && fail "four tabs spilled into More"
tap "Tasks"
wait_for "All issues|In progress.*|Todo.*" 15
tap "Threads.*"
wait_for "Fix the reconnect backoff" 5
# website has more panels than fit: the rest are under More.
open_project website
wait_for "More" 10
tap "More"
wait_for "MORE PANELS IN WEBSITE" 5
wait_for "Customize tabs"
adb shell input keyevent KEYCODE_BACK   # the sheet
wait_for "Write the landing page copy" 5

echo "== a long reply's code blocks show every line"
tap "Audit the agent config"
wait_for "# Hunk 7.*" 10
# Its last diff block has 26 lines: drawn whole, not cut to its first (#599).
# At least 10 of its 22 sp lines show, whatever the screen's density.
line=$(views | grep -E '^# Hunk 7' | head -1)
read -r _ top _ bottom <<< "${line#*|}"
density=$(adb shell wm density | sed -nE 's/.*: ([0-9]+).*/\1/p' | tail -1)
[ $((bottom - top)) -gt $((10 * 22 * density / 160)) ] \
  || fail "the last diff block is $((bottom - top)) px tall: cut short"
tap "Back to project"
wait_for "Write the landing page copy" 5

echo "== new-thread screen"
# Opens New thread from project $1's hub.
open_new_thread() {
  open_project "$1"
  tap "New thread"
  wait_for "What should it do\?"
}
open_new_thread halicarnassus
wait_for "Working in halicarnassus"     # the project it was opened from, not a picker
wait_for "Model: Opus 5.5.*" 10         # the folder's default, nothing remembered yet
wait_for "Permissions: Auto.*"          # Auto until another is chosen
tap "Back to project"                   # empty: nothing is kept
wait_gone "Back to new thread" 5
# Another folder reads its own models, with its own default (the fake host's
# website project defaults to Sonnet).
wait_for "Fix the reconnect backoff"
open_new_thread website
wait_for "Model: Sonnet 5.5.*" 10
# Choices stick: Haiku and Plan here...
tap "Model: .*"
wait_for "Haiku 5.5"
tap "Haiku 5.5"
adb shell input keyevent KEYCODE_BACK   # the sheet
wait_for "Model: Haiku 5.5.*"
tap "Permissions: .*"
wait_for "Plan"
tap "Plan"                              # closes the sheet
wait_for "Permissions: Plan.*"
tap "Back to project"
wait_for "Write the landing page copy"
# ...are what the next new thread starts with, in any project.
open_new_thread halicarnassus
wait_for "Model: Haiku 5.5.*" 10
wait_for "Permissions: Plan.*"
tap "Back to project"
wait_for "Fix the reconnect backoff"

echo "== send"
tap "Fix the reconnect backoff"
wait_for "Message"
echo "== a code block scrolls before the conversation slides"
# The last reply's code is wider than the screen: dragging inside it scrolls
# it (left, then most of the way back right) and leaves the conversation be.
wait_for "const BACKOFF_MS.*" 10
line=$(views | grep -E '^const BACKOFF_MS' | head -1)
read -r l t r b <<< "${line#*|}"
y=$(((t + b) / 2))
adb shell input swipe $((r - 40)) $y $((l + 40)) $y 400
sleep 1
adb shell input swipe $((l + 60)) $y $((l + 60 + (r - l) / 2)) $y 250
sleep 1
views | grep -qE '^Search threads…\|' && fail "dragging a code block slid the conversation away"
wait_for "Message" 5
tap "Message"
type_text "smoke one"
tap "Send"
wait_for "You said: smoke one" 15
wait_for "Message" 60                  # the turn ended

echo "== send while the Mac is unreachable"
kill -STOP "$host_pid"
wait_for "Can't reach.*" 90   # 40-60 s to notice
tap "Message"
type_text "smoke offline"
tap "Send"
wait_for "smoke offline" 5
wait_for "Waiting to send.*" 5
# Cancelled while waiting: it comes back as the draft and never goes.
tap "Cancel"
wait_for "smoke offline" 5
views | grep -qiE '^Waiting to send' && fail "a cancelled message still shows as waiting"
adb shell input keyevent KEYCODE_MOVE_END
for _ in $(seq 1 14); do adb shell input keyevent KEYCODE_DEL; done
type_text "smoke held"
tap "Send"
wait_for "Waiting to send.*" 5
# Back to the hub, then the Projects screen; the message stays with the app, listed there.
adb shell input keyevent KEYCODE_BACK   # the keyboard
adb shell input keyevent KEYCODE_BACK   # the conversation slides away, to the hub
wait_for "Search threads…" 5
tap "Back to projects"
wait_for "Waiting to send" 5
kill -CONT "$host_pid"
for _ in $(seq 1 60); do grep -qi 'text: "smoke held"' "$OUT/fake-host.log" && break; sleep 1; done
sleep 3
sent=$(grep -ci 'text: "smoke held"' "$OUT/fake-host.log" || true)
[ "$sent" = 1 ] || fail "the held message reached the Mac $sent times, not once"
grep -qi 'text: "smoke offline"' "$OUT/fake-host.log" && fail "the cancelled message reached the Mac"
views | grep -qiE '^Waiting to send' && fail "a sent message still shows as waiting"
open_project halicarnassus
tap "Fix the reconnect backoff"
wait_for "You said: smoke held" 15
wait_for "Message" 60                  # the turn ended

echo "== a message that went out can't be cancelled"
# The host freezes first, so the message leaves while the phone still thinks
# it's connected, and no reply comes. When the phone notices, it's held as
# sent: Cancel must refuse, and it goes again (same op) for the Mac to dedupe.
kill -STOP "$host_pid"
tap "Message"
type_text "smoke sent"
tap "Send"
wait_for "Can't reach.*" 90   # 40-60 s to notice
wait_for "Waiting to send.*" 5
tap "Cancel"
wait_for "Already sent" 5
kill -CONT "$host_pid"
wait_for "You said: smoke sent" 60
wait_for "Message" 60                  # the turn ended
# The keyboard leaves room for little of the transcript: put it away (only if
# it's up, as Back would otherwise leave the thread) so both replies would show.
if adb shell dumpsys input_method | grep -q 'mInputShown=true'; then
  adb shell input keyevent KEYCODE_BACK
  sleep 1
fi
shown=$(views | grep -ciE '^You said: smoke sent' || true)
[ "$shown" = 1 ] || fail "the sent message ran $shown times"

echo "== stop"
tap "Message"
type_text "smoke stop"
tap "Send"
tap_when "Stop" 15
wait_for "Interrupted.*" 15

echo "== the conversation slides over its hub"
# Back slides the conversation completely off to the right: its project's hub
# fills the screen, and swiping left on Threads pulls the conversation back in.
hide_keyboard
adb shell input keyevent KEYCODE_BACK
wait_for "Search threads…" 5
views | grep -qE '^Message\|' && fail "the conversation still shows over the hub"
swipe_left
wait_for "Message" 5
views | grep -qE '^Search threads…\|' && fail "the hub shows under the conversation"
# A swipe right anywhere on it shows the hub too, and swiping right on the hub reveals Projects.
swipe_right
wait_for "Search threads…" 5
swipe_right
wait_for "Settings" 5
swipe_left
wait_for "Search threads…" 5
views | grep -qE '^Settings\|' && fail "the Projects screen still shows after swiping left"

echo "== a thread's draft survives checking Tasks"
tap "Add a dark theme"
wait_for "Message|Steer the agent" 10   # it's running: the composer steers
tap "Message|Steer the agent"
type_text "smoke draft"
hide_keyboard
swipe_right
wait_for "Search threads…" 5
wait_for "smoke draft" 5                # the thread's row says what's unsent
wait_for "Draft" 5
tap "Tasks"
wait_for "All issues|In progress.*|Todo.*" 15
tap "Threads.*"
wait_for "smoke draft" 5
swipe_left
wait_text "smoke draft" 5

echo "== a new thread's draft is listed, kept and discarded"
swipe_right
wait_for "Search threads…" 5
tap "New thread"
wait_for "What should it do\?"
type_text "smoke new draft"
# Its own model, not the one new threads start with now (Haiku).
tap "Model: .*"
wait_for "Sonnet 5.5"
tap "Sonnet 5.5"
adb shell input keyevent KEYCODE_BACK   # the sheet
wait_for "Model: Sonnet 5.5.*"
tap "Back to project"
wait_for "Search threads…" 5
wait_gone "Back to new thread" 5        # closed to its draft: nothing peeks
wait_for "smoke new draft" 5            # its row, at the top of the threads
wait_for "Discard draft" 5
tap "Tasks"
wait_for "All issues|In progress.*|Todo.*" 15
tap "Threads.*"
wait_for "smoke new draft" 5
tap "[Ss]moke new draft"
wait_text "smoke new draft" 5
tap "Back to project"
wait_gone "Back to new thread" 5
# New threads start with Haiku again; the draft keeps Sonnet.
tap "New thread"
wait_for "Model: Sonnet 5.5.*" 10
tap "Model: .*"
wait_for "Haiku 5.5"
tap "Haiku 5.5"
adb shell input keyevent KEYCODE_BACK   # the sheet
wait_for "Model: Haiku 5.5.*"
tap "Back to project"                   # empty: nothing is kept
wait_gone "Back to new thread" 5
# Both drafts outlive the app.
adb shell am force-stop "$APP"
adb shell am start -n "$APP/.MainActivity" >/dev/null
wait_for "Search threads…" 20
wait_for "smoke new draft" 10
wait_for "smoke draft" 5
tap "[Ss]moke new draft"
wait_text "smoke new draft" 5
wait_for "Model: Sonnet 5.5.*" 10       # the draft's own choice
tap "Discard draft"
wait_for "Search threads…" 5
wait_gone "smoke new draft" 5
# Discarding from the list can be undone.
tap "New thread"
wait_for "What should it do\?"
type_text "smoke undo"
tap "Back to project"
wait_for "smoke undo" 5
tap "Discard draft"
wait_for "Undo" 5
tap "Undo"
wait_for "smoke undo" 5
tap "Discard draft"
wait_gone "smoke undo" 5
# Emptying a thread's composer drops its draft.
tap "Add a dark theme"
wait_text "smoke draft" 10
tap "Message|Steer the agent"
adb shell input keyevent KEYCODE_MOVE_END
for _ in $(seq 1 11); do adb shell input keyevent KEYCODE_DEL; done
hide_keyboard
swipe_right
wait_for "Search threads…" 5
wait_gone "smoke draft" 5
tap "Back to projects"
wait_for "Settings" 5

echo "== a second Mac"
second_port=$((PORT + 2))
"$CORE/target/debug/fake-host" --port "$second_port" --lan "10.0.2.2:$second_port" --name "Studio Mac" \
  > "$OUT/second-host.log" 2>&1 &
second_pid=$!
second=""
for _ in $(seq 1 20); do
  second=$(sed -n 's/^pairing link: //p' "$OUT/second-host.log")
  [ -n "$second" ] && break
  sleep 0.5
done
[ -n "$second" ] || fail "the second fake host printed no pairing text"
tap "Switch computer, .*"
wait_for "Pair another computer" 5
tap "Pair another computer"
wait_for "Or paste the pairing code"
tap "Or paste the pairing code"
type_text "$second"
adb shell input keyevent KEYCODE_ENTER
wait_for "Codes match"
tap "Codes match"
# Back in the drawer, on the new Mac; both are in the header switcher.
wait_for "Studio Mac" 15
wait_for "Pick an auth method" 15
tap "Switch computer, .*"
wait_for "Fake Mac.*" 5
wait_for "Studio Mac.*" 5
tap "Switch computer, .*"
# A message on the second Mac goes to it, not the first.
open_project halicarnassus
tap "Fix the reconnect backoff"
wait_for "Message"
tap "Message"
type_text "smoke second"
tap "Send"
wait_for "You said: smoke second" 15
grep -qi 'text: "smoke second"' "$OUT/second-host.log" || fail "the second Mac never got its message"
grep -qi 'text: "smoke second"' "$OUT/fake-host.log" && fail "the first Mac got the second's message"
wait_for "Message" 60                  # the turn ended
hide_keyboard
adb shell input keyevent KEYCODE_BACK   # the conversation slides away, to the hub
wait_for "Search threads…" 5
tap "Back to projects"
wait_for "Settings" 5
# Switching Macs in the header dropdown shows the first one's projects again.
tap "Switch computer, .*"
wait_for "Fake Mac.*" 5
tap "Fake Mac.*"
wait_for "Fake Mac" 5
wait_for "Connected.*|Pick an auth method" 10

echo "== a used pairing code is refused"
# The host spent the code when it answered the first pairing: unpair it (the
# second Mac stays), and the same text must be turned away, asking for a new code.
tap "Settings"
wait_for "Paired computers"
wait_for "Studio Mac"
tap "Unpair this phone"                  # the first card: the first Mac
wait_for "Unpair this phone\?"
tap "Unpair"
wait_for "Paired computer" 10
views | grep -qE '^Fake Mac\|' && fail "the unpaired Mac still shows in Settings"
wait_for "Studio Mac"
# Exercise the Text size setting in Settings -> Appearance (visible below the single Mac card).
wait_for "Text size" 5
tap "Small"
wait_for "Small · 88%" 5
adb shell input keyevent KEYCODE_BACK   # Settings
wait_for "Settings" 5
tap "Switch computer, .*"
wait_for "Pair another computer" 5
tap "Pair another computer"
wait_for "Or paste the pairing code"
tap "Or paste the pairing code"
type_text "$pairing"
adb shell input keyevent KEYCODE_ENTER
wait_for "The computer has no pairing code on offer.*" 20
# Giving up goes back to the drawer, the second Mac still there.
tap "Cancel|Scan a new code"
wait_for "Close" 5
tap "Close"
wait_for "Studio Mac" 5

alive
echo "PASS"
