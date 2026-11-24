#!/bin/sh
# Build a release Halicarnassus.app in target/release/.
# HAL_RELEASE_VERSION=X.Y.Z makes it a release build of that version, which
# updates itself from GitHub releases (build.rs, src/updater.rs).
set -eu
cd "$(dirname "$0")/.."
cargo build --release
# The UI: every built-in plugin as a WebAssembly component.
cargo build --release --target wasm32-wasip2 --manifest-path plugins/Cargo.toml
app=target/release/Halicarnassus.app
# A release build (.github/workflows/release.yml) takes its version from its tag.
version=${HAL_RELEASE_VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/halicarnassus "$app/Contents/MacOS/halicarnassus"
# The `hal` CLI threads use to drive the app (the skill points at this copy).
cp target/release/hal "$app/Contents/MacOS/hal"
# Covers the window with a picture of itself while the app restarts in place.
# In Helpers, not MacOS, so macOS doesn't take it for a second copy of the app.
mkdir -p "$app/Contents/Helpers"
cp target/release/hal-curtain "$app/Contents/Helpers/hal-curtain"
cp assets/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
# For the About card (`app-info`): plugins draw PNGs, not .icns.
cp assets/icon.png "$app/Contents/Resources/icon.png"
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
  <key>CFBundleName</key><string>Halicarnassus</string>
  <key>CFBundleDisplayName</key><string>Halicarnassus</string>
  <key>CFBundleIdentifier</key><string>dev.halicarnassus.app</string>
  <key>CFBundleExecutable</key><string>halicarnassus</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${version}</string>
  <key>CFBundleVersion</key><string>${version}</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
echo "built $app"
