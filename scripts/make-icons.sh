#!/bin/sh
# Regenerate assets/icon.png and assets/AppIcon.icns from assets/icon.svg.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
swiftc -O scripts/render-icon.swift -o "$tmp/render-icon"
iconset="$tmp/AppIcon.iconset"
mkdir "$iconset"
for size in 16 32 128 256 512; do
  "$tmp/render-icon" assets/icon.svg "$iconset/icon_${size}x${size}.png" "$size"
  "$tmp/render-icon" assets/icon.svg "$iconset/icon_${size}x${size}@2x.png" "$((size * 2))"
done
iconutil -c icns "$iconset" -o assets/AppIcon.icns
"$tmp/render-icon" assets/icon.svg assets/icon.png 512
rm -rf "$tmp"
echo "wrote assets/AppIcon.icns and assets/icon.png"
