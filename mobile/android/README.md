# Halicarnassus for Android

The phone app for Halicarnassus: it pairs with a Mac running Hali (over
Tailscale) and shows its projects and threads, streams transcripts, and sends
messages, answers and new threads.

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
./gradlew assembleDebug                              # app/build/outputs/apk/debug/app-debug.apk
./gradlew assembleDebug -Phal.noTailnetCheck=true    # for the emulator, see below
./gradlew lintDebug
```

The first build compiles the Rust core for arm64 and x86_64, which takes a
few minutes. `-Phal.noTailnetCheck=true` skips the check that the phone is on
a Tailscale network (an emulator never is). Debug builds also accept a
pairing host outside the tailnet (`10.0.2.2`, the Mac as seen from the
emulator), so for the fake host a plain debug build is enough.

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

   It prints the pairing text (`HAL-PAIR-2 10.0.2.2:7841 <code>`) and an
   `adb shell input text '…'` command that types it. It has made-up projects
   and threads, streams replies, and has a pending permission prompt and a
   question to answer. It allows pairing by itself after 2 seconds and logs
   every request it gets. `--chunk-ms 400` streams slower, `--devices <file>`
   keeps paired phones across restarts.

3. **Install and open the app:**

   ```sh
   adb install -r app/build/outputs/apk/debug/app-debug.apk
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

## Smoke test

```sh
mobile/android/smoke-test.sh
```

It builds the app and the fake host, then boots its own read-only `hal-test`
emulator on port 5580 (or uses `ANDROID_SERIAL`, if it names a running
emulator). It refuses anything that isn't an emulator. Then it drives the app:

- pair, then open the new-thread form and check each folder's default model
- send a message, then send while the Mac is unreachable (the host is paused),
  cancel it, and close the screen on another
- check that a message that went out can't be cancelled
- stop a running turn

Each step checks what's on screen and that the app is still running. It
prints `PASS` and leaves nothing running. On failure it saves a screenshot and
the crash log in `/tmp/hal-smoke`. A run takes a few minutes, most of it the
emulator's boot.
