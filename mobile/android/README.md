# Halicarnassus for Android

The phone app for Halicarnassus: it pairs with a Mac running Hali and shows
its projects and threads, streams transcripts, and sends messages, answers
and new threads.

It reaches the Mac by either of two paths (the proto's "Paths"): the **local
network**, directly, when the phone is on the Mac's network (the Mac
advertises itself with Bonjour), and **Tailscale**, from anywhere, when the
phone has Tailscale on. It prefers the local network, moves over when it
turns up, and falls back to Tailscale when it fails. With neither, it shows
the Mac as unreachable until the network changes. The core makes these
choices; the app tells it which networks the phone is on and what Bonjour
finds.

- `app/`: the Kotlin and Jetpack Compose app.
- `../core/`: the Rust core it runs on (connection, encryption, state), shared
  with a future iOS app. Gradle builds it and generates its Kotlin bindings.
- `../core/fake-host/`: a stand-in for the Mac, to run the app against.
- `smoke-test.sh`: an end-to-end test on an emulator.

## Setup

On a Mac with Homebrew:

```sh
brew install openjdk@21 android-commandlinetools
rustup target add aarch64-linux-android x86_64-linux-android
cargo install cargo-ndk
export JAVA_HOME=/opt/homebrew/opt/openjdk@21
export ANDROID_HOME=/opt/homebrew/share/android-commandlinetools
export PATH=$ANDROID_HOME/platform-tools:$ANDROID_HOME/emulator:$PATH
sdkmanager "platform-tools" "emulator" "platforms;android-37.2" \
  "ndk;29.0.14206865" "system-images;android-36;google_apis;arm64-v8a"
echo no | avdmanager create avd -n hal-test -d pixel_8 \
  -k "system-images;android-36;google_apis;arm64-v8a"
```

`hal-test` is the AVD the smoke test uses by default. One is enough.

## Build

```sh
cd mobile/android
./gradlew assembleDebug          # app/build/outputs/apk/debug/app-debug.apk
./gradlew testDebugUnitTest      # the JVM unit tests
./gradlew lintDebug
```

The first build compiles the Rust core for arm64 and x86_64, which takes a
few minutes. The emulator reaches the fake host by the local-network path: it
is on (virtual) Wi-Fi, and `10.0.2.2`, the Mac as seen from the emulator, is a
private address, so debug and release builds both accept it. Debug builds also
accept loopback and Tailscale names outside `.ts.net`.

The core has its own tests: `cargo test --manifest-path mobile/core/Cargo.toml`.

## Run it on an emulator, against the fake host

**Only ever on an emulator.** The steps below clear the app's data and pair it
with a test host. With a phone plugged in, an `adb` command without a target
could land on it. So always set `ANDROID_SERIAL` to the emulator and check it
is one.

1. **Start a headless emulator** on a port of its own (here 5580), read-only so
   nothing sticks in the image:

   ```sh
   emulator -avd hal-test -port 5580 -read-only -no-window -no-audio \
     -no-boot-anim -gpu swiftshader_indirect -no-snapshot > /tmp/emulator.log 2>&1 &
   export ANDROID_SERIAL=emulator-5580
   adb wait-for-device shell 'while [ -z "$(getprop sys.boot_completed)" ]; do sleep 2; done'
   adb shell getprop ro.kernel.qemu    # must print 1: it's an emulator
   adb shell settings put global hide_error_dialogs 1   # a slow boot's ANR dialogs
   ```

2. **Start the fake host** in another terminal:

   ```sh
   cd mobile/core && cargo run -p fake-host -- --port 7841
   ```

   It prints the pairing text (`HAL-PAIR-3 id=<mac id> code=<code>
   lan=10.0.2.2:7841`) and an
   `adb shell input text '…'` command that types it. It has made-up projects
   and threads, streams replies, and has a pending permission prompt and a
   question to answer. It allows pairing by itself after 2 seconds and logs
   every request it gets. `--chunk-ms 400` streams slower, `--devices <file>`
   keeps paired phones across restarts, `--lan <ip>:<port>` changes the
   local address it offers, and `--ts <name>:<port>` offers a Tailscale path
   too (the emulator has no Tailscale, so it never takes it). It doesn't
   advertise itself with Bonjour: the app uses the link's address.
   `--misbehave huge|deflate|redirect|refusal|pings` makes it act like
   something on the local network pretending to be the Mac: a 1 GiB
   WebSocket frame, an upgrade agreeing to compression, a redirect, a refusal
   whose text points elsewhere, or a stream of pings that never reads. The
   app must hang up and say why in its own words.

3. **Install, clear and open the app.** Always clear it first: an image
   booted without `-read-only` keeps whatever a past run paired it with,
   which may be a real computer, and its name would show in screenshots.

   ```sh
   adb install -r app/build/outputs/apk/debug/app-debug.apk
   adb shell pm clear com.halicarnassus.android
   adb shell am start -n com.halicarnassus.android/.MainActivity
   ```

4. **Pair through the paste field.** Tap "Or paste the pairing code"
   (coordinates come from `uiautomator`, below), run the `adb shell input text`
   command the fake host printed, press Enter
   (`adb shell input keyevent KEYCODE_ENTER`), then tap **Codes match**. The
   app has no pairing link from outside: on a real phone the code comes from
   the in-app scanner or a paste.

5. **Take screenshots:**

   ```sh
   adb exec-out screencap -p > /tmp/shot.png
   ```

   To tap something, find it in the view tree:

   ```sh
   adb shell uiautomator dump /sdcard/ui.xml && adb shell cat /sdcard/ui.xml
   adb shell input tap <x> <y>        # the centre of the view's bounds
   adb shell input text "Hello%sthere"   # %s is a space
   ```

   Dark mode: `adb shell cmd uimode night yes` (`no` to go back).

6. **Stop everything** when done: `adb emu kill` and Ctrl-C the fake host. Also
   delete `/sdcard/ui.xml` if you dumped it.

## Run it on an emulator, against a Mac test instance

To try the app against the real Mac app (its plugins, real conversations),
pair the emulator with a test instance. Same rule: emulator only, with
`ANDROID_SERIAL` set and checked. Never pair with the app you work in.

1. **Start a test instance** from your checkout, in the background, with its own
   data dir (seed it with `sqlite3 <real db> ".backup <copy>"` for real
   conversations):

   ```sh
   HAL_DATA_DIR=/tmp/hal-e2e HAL_BACKGROUND=1 HAL_EXIT_AFTER=1800 HAL_GRANT_ALL=1 \
     HAL_REMOTE_TCP=47490 HAL_REMOTE_LINK_HOST=10.0.2.2 \
     ./target/debug/halicarnassus > /tmp/hal-e2e.log 2>&1 &
   ```

   `HAL_REMOTE_TCP` listens on `127.0.0.1:47490`, which the emulator reaches as
   `10.0.2.2:47490` (`HAL_REMOTE_LINK_HOST` puts that in the link). Wait until
   `HAL_DATA_DIR=/tmp/hal-e2e hal whoami` answers. If it shows the welcome
   screen, get past it (`hal click key:next hal.onboarding`, then `key:skip`).
2. **Turn remote access on and offer a code:** `"remote_enabled": true` in
   `/tmp/hal-e2e/settings.json` (or Settings → Remote), then
   `hal run hal.remote/pair`.
3. **Read the link from the log:** a test instance logs the whole link, already
   offering `lan=10.0.2.2:47490`, which the emulator dials:

   ```sh
   HAL_DATA_DIR=/tmp/hal-e2e hal log | grep 'test pairing link'
   ```

   Don't use the pane's Copy link button: it writes your Mac's clipboard.
4. **Pair:** paste the link into the app's paste field (`adb shell input text`,
   quoting it), tap **Codes match**, then allow it on the instance: find the
   prompt's Allow button with `hal ui hal.remote` and `hal click` it.
5. **Shut it down:** kill the instance by the pid `whoami` gives (check the data
   dir is yours), stop the emulator, remove `/tmp/hal-e2e*`.

## Installing on a phone

```sh
mobile/android/install-phone.sh            # build, find the phone, install, open
mobile/android/install-phone.sh --find     # only check the phone is reachable
```

It builds the debug APK, finds a paired phone with Wireless debugging on (over
mDNS, or USB if one is plugged in) and installs it, through its own adb server
on port 5039. The long-running default server can get "No route to host" from
the phone, because macOS keeps it off the local network.

## Smoke test

```sh
mobile/android/smoke-test.sh
```

It builds the app and the fake host, then boots its own read-only `hal-test`
emulator on port 5580 (or uses `ANDROID_SERIAL`, if it names a running
emulator). It refuses anything that isn't an emulator. Then it drives the app:

- fend off fake Macs (`--misbehave`, each on the next port): the app stays up,
  shows its own text for each, and never the fake one's
- pair, then open the new-thread form and check each folder's default model
- send a message, then send while the Mac is unreachable (the host is paused),
  cancel it, and close the screen on another
- check that a message that went out can't be cancelled
- stop a running turn

Each step checks what's on screen and that the app is still running. It
prints `PASS` and leaves nothing running. On failure it saves a screenshot, the
screen's views, the crash and not-responding log and the fake hosts' logs in
`/tmp/hal-smoke`. A run takes a few minutes, most of it the
emulator's boot.
