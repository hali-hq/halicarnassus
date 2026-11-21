#!/bin/sh
# Regenerate assets/icon.png and assets/AppIcon.icns by path-tracing the icon
# (scripts/render-icon.swift). Takes about a minute.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
swiftc -O scripts/render-icon.swift -o "$tmp/render-icon"
"$tmp/render-icon" "$tmp/master.png" 1024 2048
iconset="$tmp/AppIcon.iconset"
mkdir "$iconset"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$tmp/master.png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" "$tmp/master.png" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o assets/AppIcon.icns
cp "$iconset/icon_512x512.png" assets/icon.png
rm -rf "$tmp"
echo "wrote assets/AppIcon.icns and assets/icon.png"
