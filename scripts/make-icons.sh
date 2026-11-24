#!/bin/sh
# Regenerate the app icons by path-tracing the icon (scripts/render-icon.swift),
# about a minute:
#   assets/AppIcon.icns, assets/icon.png                 Halicarnassus (release builds)
#   assets/AppIcon-source.icns, assets/icon-source.png   Halicarnassium (built from source):
#                                                        the same render as a blueprint
#                                                        (scripts/blueprint-icon.swift)
# `--blueprint-only` skips the render and makes the blueprint from AppIcon.icns.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# icns <master.png> <name>: assets/<name>.icns and the 512 px PNG beside it.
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
fi

swiftc -O scripts/blueprint-icon.swift -o "$tmp/blueprint-icon"
"$tmp/blueprint-icon" "$tmp/master.png" "$tmp/blueprint.png"
icns "$tmp/blueprint.png" AppIcon-source
cp "$tmp/AppIcon-source.iconset/icon_512x512.png" assets/icon-source.png
echo "wrote the icons in assets/"
