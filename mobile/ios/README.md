# Halicarnassus for iOS

The iPhone (and iPad) app for Halicarnassus, in SwiftUI. It's the Android
app (`../android`) for iOS, on the same Rust core (`../core`), which does the
connection, encryption, state, path choice and markdown. The Swift side only
adds what iOS has to do itself (TCP sockets, timers, the Keychain, network
changes) and the screens. It runs on iOS 18 and later (iPhone and iPad).

It has (stages 1 to 5 of T-rbdz): pairing by scanning the Mac's QR code
or pasting its text, several Macs, the drawer and each project's hub with
its threads, the conversation (its transcript, the composer, approvals and
questions, and new threads), plugin views (a project's panels in its hub's
tabs, a conversation's beside it, app-wide ones from the drawer, and code
blocks a Mac plugin draws), Settings, the themes and text sizes, the Mac's
app icons, and notifications while the app runs.

Notifications come over each Mac's own connection, so only while the app is
open or for about half a minute after it leaves the screen (then its
connections pause). Notifications while it's closed need push (APNs,
T-pulb). Scanning needs a camera, so it's untested until someone runs the app
on a device; the Simulator has none, and the Scan button is hidden there.

- `Hal/`: the app.
  - `SocketTransport.swift`: the core's sockets on `NWConnection`: reads in
    chunks, idle reads, paced writes and the write timeout, as Android's
    `SocketTransport.kt`.
  - `CredentialStore.swift`: the paired Macs, in Android's layout. Tokens in
    the Keychain (this device only, after first unlock), the rest in defaults.
  - `Network.swift`: which networks the phone is on (`NWPathMonitor`, and
    Tailscale by its addresses) and Bonjour discovery of paired Macs
    (`NWBrowser`, resolved with DNS-SD), fed to the core, which picks the path.
  - `Machine.swift`: one Mac's `HalClient`, its state and the core's `Platform`.
  - `Hub.swift`, `MachineRegistry.swift`: every paired Mac, the one chosen, a
    pairing under way, the networks and the app's comings and goings.
  - `Navigation.swift`: the hub under everything, the conversation sliding
    over it (drag it right from anywhere to slide it away), the drawer over
    both, Settings and pairing another Mac as sheets.
  - `Drawer.swift`, `ProjectHubScreen.swift`, `ThreadRows.swift`,
    `ProjectTabPrefs.swift`: the drawer, a project's hub (its threads,
    subthreads folded, the folds kept per Mac) and what it remembers.
  - `ThreadScreen.swift`: a conversation (its `ThreadModel`), the composer
    and what's on its way above it. `TranscriptState.swift` keeps an open
    thread's items, one observed `ItemBox` each, so a streaming reply redraws
    its own row; `ToolGroups.swift` folds runs of tool calls.
    `Transcript.swift` draws the rows (messages, thinking, calls, approvals,
    questions, turn ends), `Markdown.swift` the core's markdown model, and
    `CodeFence.swift` every fenced code block (a plugin-claimed one through
    `FenceCard.swift`, else plain code).
  - `Machine+Threads.swift`: sends and new threads held by the Machine while
    disconnected, their texts back as drafts when they fail, and the thread
    calls (stop, unqueue, model, effort, answers, images, photo uploads).
  - `NewThreadScreen.swift`, `NewThreadPrefs.swift`: a new thread, starting
    with the last one's model, effort, mode and worktree.
  - `DraftStore.swift`, `HubDrafts.swift`: unsent text (a thread's composer,
    whole new threads), kept across restarts in Android's format; new-thread
    drafts are listed at the top of the project's threads.
  - `ComposerMeta.swift`: the model chip and context ring, and the model,
    context and permissions sheets.
  - `HalImages.swift`, `Gallery.swift`, `Attachments.swift`: the Mac's
    pictures (cached in memory and in Caches), the full-screen viewer, and
    photos picked to send.
  - Plugin views (Android's `PluginView.kt` and its neighbours), drawn from
    the core's trees and scenes:
    - `PluginStore.swift`: a Mac's mounted views (one object each, so a new
      tree redraws only the screens showing it), scenes and icons.
    - `UiTreeModel.swift`: a tree as SwiftUI draws it; a new tree reuses the
      node objects of every subtree that didn't change, so only what changed
      redraws.
    - `PluginView.swift`, `UiFlexLayout.swift` (the flex box, as a SwiftUI
      `Layout`), `PluginInteractive.swift` (inputs, menus, lazy lists,
      splits, terminals, files, ⋮ commands, refused capabilities),
      `PluginSlot.swift` (panels in panels), `PluginMarkdown.swift`.
    - `VectorScene.swift`, `VectorViewer.swift`: scenes on a `Canvas`, and
      full screen with pinch zoom that redraws the vectors, not a bitmap.
    - `Panels.swift`, `ProjectPanelView.swift`: mounting panels and their
      states, the conversation's panels pane, app panels, the hub's tab and
      Customize tabs. `FenceCard.swift`: code blocks a plugin draws.
    - `ThemeTokens.swift`: the token table plugins' colors resolve against.
    - `DebugPanel.swift`: debug builds launched with
      `-hal-debug-panel panel:fake/kitchen-sink` show a panel on its own.
  - `PairView.swift`, `QRScanner.swift`: pairing, by VisionKit's data scanner
    (where there's a camera) or pasted text, both read by `pairingInfo(fromText:)`.
  - `SettingsView.swift`, `AppearanceView.swift`, `SettingsStrings.swift`:
    Settings (the Macs, notifications, Appearance) and the Appearance sheet the
    first pairing offers (text size, theme, app icon).
  - `Theme.swift`: the themes (System, Dark, Light, OLED Black, Glass), their
    palettes and the colors the screens draw with (`HalColors`, dynamic colors
    that resolve by light or dark and the theme's variant, a UIKit trait), the
    text sizes (Dynamic Type steps from the phone's) and `HalRadii`.
    `ThemeTokens.swift` turns a palette into the token table plugins draw with.
  - `AppIcon.swift`: the seven app icons, as alternate icons.
    `Assets.xcassets` holds them and their art for the picker, made by
    `make-icons.sh` from the Mac's renders (full-bleed and square).
  - `Notifications.swift`: thread notifications (finished, needs input,
    failed), their settings, de-duplication, and opening a tapped one's thread.
  - `Common.swift`, `ThreadTheme.swift`: shared pieces.
  - `UITestMode.swift`: debug builds launched by the UI tests (`HAL_UI_TEST=1`):
    test-only accessibility values, and the pulsing dots held still.
- `HalTests/`: unit tests (the credential store, a disposed connection
  letting go of its core, tool groups, transcript patches, drafts, the
  composer's labels, pairing text, appearance and notification settings,
  notification text and de-duplication, the palettes and the icons).
- `HalUITests/`: the UI tests `smoke-test.sh` runs, each launching the app
  through `UITestApp.swift` (in its UI-test mode). `DesignShotsUITests`
  isn't a test: it screenshots the screens a design pass looks at (pairing,
  the codes, Appearance, the drawer, a hub and a panel tab, a thread with the keyboard and
  its model sheet, Settings, Add Mac, the unreadable store), and is skipped
  unless `HAL_DESIGN_SHOTS` names a folder; `smoke-test.sh --shots` runs it
  in light and dark. Its environment is the smoke test's
  (`TEST_RUNNER_HAL_PAIR_LINK_6`, else `_5`), plus `HAL_DESIGN_ARGS` for launch
  arguments: `-appearance.theme glass -appearance.fontScale xl` pick the
  theme and text size. `HAL_DESIGN_TAG` names the set. Set the Simulator's
  own text size with `simctl ui <device> content_size …`.
- `project.yml`: the Xcode project, for XcodeGen. `Hal.xcodeproj` is
  generated from it and not checked in.
- `build-core.sh`: builds the core for iOS and the Simulator, generates the
  Swift bindings (`HalCore.swift`) and packages `HalCore.xcframework`, all in
  `build/core`. The Xcode project runs it before every build.

## Setup

On a Mac with Xcode (with an iOS Simulator runtime) and Homebrew:

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
brew install xcodegen
```

## Build

```sh
cd mobile/ios
./build-core.sh --debug         # once, so Xcode finds the XCFramework
xcodegen generate               # Hal.xcodeproj, after project.yml changes or new files
xcodebuild -project Hal.xcodeproj -scheme Hal -derivedDataPath build/DerivedData \
  -destination 'generic/platform=iOS Simulator' build
```

Or open `Hal.xcodeproj` in Xcode. Xcode's Debug configuration builds the core
with cargo's dev profile, and Release with the release profile (with LTO,
about 30 s a target from clean). After that, with no Rust changes,
`build-core.sh` takes a second or two and Xcode recompiles nothing. The Simulator build is for
Apple silicon only.

The core's own tests: `cargo test --manifest-path mobile/core/Cargo.toml`.

## Run it on the Simulator, against the fake host

The Simulator shares the Mac's network, so the app reaches the fake host on
loopback, which debug builds accept. Keep to a device of your own, booted
headless (no Simulator window): the steps below pair it with a test host.

1. **A device**, made once and booted without the Simulator app:

   ```sh
   udid=$(xcrun simctl create hal-ios-dev com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro \
     com.apple.CoreSimulator.SimRuntime.iOS-27-2)
   xcrun simctl boot $udid && xcrun simctl bootstatus $udid
   ```

2. **The fake host**, in another terminal (`--lan` puts the loopback address
   in the pairing text):

   ```sh
   cd mobile/core && cargo run -p fake-host -- --port 7841 --lan 127.0.0.1:7841
   ```

   It prints `pairing link: HAL-PAIR-3 id=… code=… lan=127.0.0.1:7841`.
   `../android/README.md` lists its other options.

3. **Install and open the app:**

   ```sh
   xcrun simctl install $udid build/DerivedData/Build/Products/Debug-iphonesimulator/Hal.app
   xcrun simctl launch $udid com.halicarnassus.ios
   ```

   Launching with `-hal-reset` (debug builds) forgets every pairing first;
   `-hal-unreadable` shows the screen for a store that can't be read (a
   locked device).

4. **Pair:** put the pairing text on the device's pasteboard and paste it
   with the paste button, then tap **Pair** and **Codes match**. The fake host
   allows it by itself.

   ```sh
   echo -n 'HAL-PAIR-3 id=… code=… lan=127.0.0.1:7841' | xcrun simctl pbcopy $udid
   ```

   Headless, there's nothing to tap with: the smoke test's UI test does it
   (`HalUITests/PairingUITests.swift`), or open the Simulator app if you
   want to drive it by hand.

5. **Screenshots** and dark mode:

   ```sh
   xcrun simctl io $udid screenshot /tmp/shot.png
   xcrun simctl ui $udid appearance dark      # light to go back
   ```

6. **Stop everything:** `xcrun simctl shutdown $udid` and Ctrl-C the fake
   host. `xcrun simctl delete $udid` removes the device.

## Smoke test

```sh
mobile/ios/smoke-test.sh                       # PASS, or FAIL with the logs in /tmp/hal-ios-smoke-<pid>
mobile/ios/smoke-test.sh --only ThreadUITests  # some classes (comma-separated)
mobile/ios/smoke-test.sh --shots <dir>         # also screenshots: each step in light, each screen in light and dark
mobile/ios/smoke-test.sh --dark-full           # the full suite in dark too (appearance work)
```

**Which to run:** while building, run the classes your change touches
(`--only SettingsUITests,HalTests`), and the full smoke test once before
reporting. A reviewer runs the classes a fix touched. The classes are
`HalUITests` (pairing, several Macs, the drawer and hub), `PluginViewsUITests`,
`ThreadUITests`, `SettingsUITests`, `HalTests` (unit tests) and
`DesignShotsUITests` (screenshots, needs `--shots`).

**How it's fast:** the full suite runs once, in light; dark gets a short
pass that visits each main screen once (`DesignShotsUITests`, with
`--shots`). The classes run in parallel, each against fake hosts of its own,
on clones of one Simulator device (`HAL_IOS_WORKERS` at once, by default a
quarter of the cores, 2 to 3: ThreadUITests alone takes as long as the
rest on two, and more devices only load the machine), booted while the app
builds. A template an older smoke test installed the app on is erased first:
uninstalling it from a just-booted clone leaves iOS's notification
permission behind, and SettingsUITests then gets no prompt. Only a
template named `hal-…` is erased; the script refuses any other with the app
on it. Most of the
remaining time is XCTest's own per-step cost and the streamed replies the
tests wait for.

It builds the core, the fake host and the app, then uses a Simulator device
of its own, cloned from `hal-ios-smoke` (made the first time on the newest
iOS runtime; `HAL_IOS_DEVICE` names another template), booted headless. It
starts two fake hosts on free ports ("Fake Mac" and
"Studio Mac") and runs the unit tests (Bonjour discovery among them: it
advertises a service through the Mac's mDNS) and the UI tests: a bad code is
refused, pairing compares the codes, the drawer shows the Mac's projects, the
second Mac pairs from the drawer and the two switch, a project's hub folds its
subthread and unfolds it, a thread slides over the hub and is dragged away,
after a restart the app reconnects to both with the tokens it kept and the
fold is kept, and unpairing each Mac in Settings ends on the pairing screen.
A third fake host ("Plugin Mac") takes the plugin views' UI test: a project
panel tab and Customize tabs, the tracker panel's input sent and cleared by
the Mac, its lazy list, split, menu, refused capability and ⋮ commands, a
conversation's panels pane, Token usage from the drawer with its chart full
screen, and the kitchen sink's nested slots. A fourth ("Thread Mac", replies
streaming slowly) takes the conversation's (`HalUITests/ThreadUITests.swift`):
a long transcript read further back once with the place kept, the picture
viewer, a reply streaming in and scrolled up mid-reply, Stop, the model and
context sheets, a thread's draft and a new thread's draft kept across a
restart, a tool group opened, plugin-drawn code blocks, an approval and two
questions answered, a new thread started from its draft, and Undo for a
discarded draft. A fifth ("Settings Mac") takes Settings'
(`HalUITests/SettingsUITests.swift`): no Scan button without a camera, the
theme and text size picked on the pairing screen and kept across a restart,
Settings with its Mac, notifications and Appearance, the Glass and OLED themes
on the hub and a thread, an alternate icon (answering iOS's alert),
notifications allowed when turned on (iOS's prompt), a notification for a
thread that finishes while the app is in the background, tapped to open it,
and another found in Notification Center. The app is uninstalled before each
run, so iOS asks for notifications again.
It also checks the screen for a store that can't be read (`-hal-unreadable`,
debug builds). It deletes its devices and stops the fake hosts when it's
done.

`hal-ios-smoke` (or `HAL_IOS_DEVICE`) is a template that's never booted.
Each run clones it once per worker (`hal-ios-smoke-run-<pid>-<n>`) and
deletes the clones when it ends, also on failure or Ctrl-C, so runs from
different worktrees don't collide. A run killed outright (SIGKILL) can't;
the next run deletes its devices and stops its fake hosts and xcodebuilds
(`/tmp/hal-ios-smoke-runs/<pid>/` lists what each run has going). Each class's log is `$OUT/<pass>-<class>.log`. To remove
the template:

```sh
xcrun simctl delete hal-ios-smoke
```
