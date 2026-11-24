#!/bin/sh
# Regenerate the app icons by path-tracing the temple (scripts/render-icon.swift),
# a minute or two. Settings → Appearance picks among them at runtime; each
# build's bundle has its own (scripts/bundle.sh):
#   assets/AppIcon.icns, assets/icon.png      Original, warm light: a release's
#   assets/AppIcon-pale-blue.icns,            the same in a pale blue light:
#   assets/icon-pale-blue.png                 Halicarnassium's (built from source)
#   assets/icon-blueprint.png                 the original's edges as a blueprint
#                                             (scripts/blueprint-icon.swift)
# `--blueprint-only` skips the renders and makes the blueprint from AppIcon.icns.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# icns <master.png> <name>: assets/<name>.icns, its iconset left in $tmp.
icns() {
  iconset="$tmp/$2.iconset"
  mkdir "$iconset"
  for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "$1" --out "$iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z "$double" "$double" "$1" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
  done
  iconutil -c icns "$iconset" -o "assets/$2.icns"
}

if [ "${1:-}" = --blueprint-only ]; then
  iconutil -c iconset assets/AppIcon.icns -o "$tmp/current.iconset"
  cp "$tmp/current.iconset/icon_512x512@2x.png" "$tmp/master.png"
else
  swiftc -O scripts/render-icon.swift -o "$tmp/render-icon"
  "$tmp/render-icon" "$tmp/master.png" 1024 2048
  icns "$tmp/master.png" AppIcon
  cp "$tmp/AppIcon.iconset/icon_512x512.png" assets/icon.png
  LIGHT=pale-blue "$tmp/render-icon" "$tmp/pale-blue.png" 1024 2048
  icns "$tmp/pale-blue.png" AppIcon-pale-blue
  cp "$tmp/AppIcon-pale-blue.iconset/icon_512x512.png" assets/icon-pale-blue.png
fi

swiftc -O scripts/blueprint-icon.swift -o "$tmp/blueprint-icon"
"$tmp/blueprint-icon" "$tmp/master.png" "$tmp/blueprint.png"
sips -z 512 512 "$tmp/blueprint.png" --out assets/icon-blueprint.png >/dev/null
echo "wrote the icons in assets/"
