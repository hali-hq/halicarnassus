#!/bin/sh
# Build a release-mode app bundle in target/release/:
# - Halicarnassium.app by default: a copy built from source, with the pale blue
#   icon, its own bundle id and its own data folder (~/Library/Application
#   Support/Halicarnassium), so it runs beside an installed release.
# - Halicarnassus.app with HAL_RELEASE_VERSION=X.Y.Z: a release build of that
#   version, which updates itself from GitHub releases (build.rs,
#   src/updater.rs, .github/workflows/release.yml).
# Prints the bundle's path last.
set -eu
cd "$(dirname "$0")/.."
if [ -n "${HAL_RELEASE_VERSION:-}" ]; then
  name=Halicarnassus id=dev.halicarnassus.app icon=AppIcon png=icon.png
  version=$HAL_RELEASE_VERSION
else
  name=Halicarnassium id=dev.halicarnassus.source icon=AppIcon-pale-blue png=icon-pale-blue.png
  version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
fi
cargo build --release
# The UI: every built-in plugin as a WebAssembly component.
cargo build --release --target wasm32-wasip2 --manifest-path plugins/Cargo.toml
app=target/release/$name.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/halicarnassus "$app/Contents/MacOS/halicarnassus"
# The `hal` CLI threads use to drive the app (the skill points at this copy).
cp target/release/hal "$app/Contents/MacOS/hal"
# Covers the window with a picture of itself while the app restarts in place.
# In Helpers, not MacOS, so macOS doesn't take it for a second copy of the app.
mkdir -p "$app/Contents/Helpers"
cp target/release/hal-curtain "$app/Contents/Helpers/hal-curtain"
cp "assets/$icon.icns" "$app/Contents/Resources/AppIcon.icns"
# For the About card (`app-info`): plugins draw PNGs, not .icns.
cp "assets/$png" "$app/Contents/Resources/icon.png"
# Plugin sources (for Customize, which copies them into the user's plugin
# folder) and their prebuilt components, in the same layout as plugins/.
# When the app runs on the machine it was built on, it uses plugins/ from the
# source tree instead, so Customize edits the real source.
res="$app/Contents/Resources/plugins"
mkdir -p "$res/target/wasm32-wasip2/release"
rsync -a --exclude target --exclude .DS_Store plugins/ "$res/"
cp plugins/target/wasm32-wasip2/release/*.wasm "$res/target/wasm32-wasip2/release/"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>${name}</string>
  <key>CFBundleDisplayName</key><string>${name}</string>
  <key>CFBundleIdentifier</key><string>${id}</string>
  <key>CFBundleExecutable</key><string>halicarnassus</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${version}</string>
  <key>CFBundleVersion</key><string>${version}</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <!-- The browser pane loads any page, http:// included; the app's own requests stay HTTPS-only. -->
  <key>NSAppTransportSecurity</key>
  <dict>
    <key>NSAllowsArbitraryLoadsInWebContent</key><true/>
  </dict>
  <!-- Asked when a page in the browser pane wants them (and the user allowed that site);
       without these macOS ends the app instead. -->
  <key>NSCameraUsageDescription</key><string>A web page you allowed wants to use the camera.</string>
  <key>NSMicrophoneUsageDescription</key><string>A web page you allowed wants to use the microphone.</string>
  <!-- Asked the first time the app reaches a device on this network: a paired phone,
       wireless ADB, a dev server on another machine. -->
  <key>NSLocalNetworkUsageDescription</key><string>Halicarnassus uses your local network to reach phones you've paired with it and development tools running on this network.</string>
</dict>
</plist>
PLIST
# Sign the whole bundle, so Info.plist is bound to it and macOS can tell one
# build from the next. With a stable certificate ("Halicarnassus Dev", see
# CONTRIBUTOR.md) it keeps the Local Network, Camera and Microphone grants
# across rebuilds; ad hoc, it asks again after each one. HAL_SIGN_IDENTITY
# picks the identity (`-` for ad hoc, or a certificate's name or SHA-1).
# No Hardened Runtime (`--options runtime`): Wasmtime's JIT needs writable
# executable memory, which it would forbid without an entitlement (T-a0wk).
# Release builds are signed again by .github/workflows/release.yml.
# Unset, a source build looks for "Halicarnassus Dev", then the first Apple
# Development certificate (by SHA-1, which stays unambiguous when there are
# several), then signs ad hoc. A release build signs ad hoc unless asked.
identities=$(security find-identity -v -p codesigning 2>/dev/null || true)
label=
if [ -n "${HAL_SIGN_IDENTITY:-}" ]; then
  identity=$HAL_SIGN_IDENTITY
elif [ -n "${HAL_RELEASE_VERSION:-}" ]; then
  identity=-
elif printf '%s\n' "$identities" | grep -q '"Halicarnassus Dev"$'; then
  identity="Halicarnassus Dev"
else
  dev=$(printf '%s\n' "$identities" | sed -n 's/^ *[0-9]*) \([0-9A-F]\{40\}\) "\(Apple Development: .*\)"$/\1 \2/p' | head -1)
  if [ -n "$dev" ]; then
    identity=${dev%% *} label=${dev#* }
  else
    identity=-
  fi
fi
codesign --force --deep --sign "$identity" "$app"
codesign --verify --deep --strict "$app"
if [ "$identity" = - ]; then
  echo "signed $app (ad-hoc)"
else
  echo "signed $app (${label:-$identity})"
fi
echo "built $app"
