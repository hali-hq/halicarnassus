#!/bin/sh
# The iOS app's icons, from the Mac's renders (scripts/make-icons.sh has the
# originals): the same seven, rendered full-bleed and square (iOS masks the
# corners itself), into Hal/Assets.xcassets:
#   AppIcon.appiconset, AppIcon-<Name>.appiconset   the app icon and its
#                                                   alternates (Settings → App icon)
#   IconArt-<Name>.imageset                         the same art, smaller, for
#                                                   the picker and the pairing screen
# The camera frames the Mac icon's tile edge to edge (TILE_FRAC=1). The path
# tracers take a few minutes; the Mac icons aren't touched.
set -eu
cd "$(dirname "$0")"
root=$(cd ../.. && pwd)
assets=Hal/Assets.xcassets
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

swiftc -O "$root/scripts/render-icon.swift" -o "$tmp/render-icon"
swiftc -O "$root/scripts/render-icon-promontory.swift" -o "$tmp/render-icon-promontory"
swiftc -O "$root/scripts/blueprint-icon.swift" -o "$tmp/blueprint-icon"
# iOS wants app icons opaque: drop the (all-opaque) alpha channel.
cat >"$tmp/opaque.swift" <<'EOF'
import AppKit
let a = CommandLine.arguments
let cg = NSImage(contentsOfFile: a[1])!.cgImage(forProposedRect: nil, context: nil, hints: nil)!
let ctx = CGContext(data: nil, width: cg.width, height: cg.height, bitsPerComponent: 8, bytesPerRow: 0,
                    space: CGColorSpace(name: CGColorSpace.sRGB)!,
                    bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
ctx.draw(cg, in: CGRect(x: 0, y: 0, width: cg.width, height: cg.height))
try! NSBitmapImageRep(cgImage: ctx.makeImage()!).representation(using: .png, properties: [:])!
    .write(to: URL(fileURLWithPath: a[2]))
EOF
swiftc -O "$tmp/opaque.swift" -o "$tmp/opaque"

export FULL_BLEED=1 TILE_FRAC=1
"$tmp/render-icon" "$tmp/Original.png" 1024 2048
LIGHT=pale-blue "$tmp/render-icon" "$tmp/PaleBlue.png" 1024 2048
"$tmp/blueprint-icon" "$tmp/Original.png" "$tmp/Blueprint.png"
for preset in midday golden-hour night storm; do
  case $preset in
    midday) name=Midday ;;
    golden-hour) name=GoldenHour ;;
    night) name=Night ;;
    storm) name=Storm ;;
  esac
  PRESET=$preset "$tmp/render-icon-promontory" "$tmp/$name.png" 1024 1024
done

mkdir -p "$assets"
cat >"$assets/Contents.json" <<'EOF'
{
  "info" : {
    "author" : "xcode",
    "version" : 1
  }
}
EOF
for name in Original PaleBlue Blueprint Midday GoldenHour Night Storm; do
  if [ "$name" = Original ]; then set=AppIcon; else set="AppIcon-$name"; fi
  rm -rf "$assets/$set.appiconset" "$assets/IconArt-$name.imageset"
  mkdir -p "$assets/$set.appiconset" "$assets/IconArt-$name.imageset"
  "$tmp/opaque" "$tmp/$name.png" "$assets/$set.appiconset/icon.png"
  cat >"$assets/$set.appiconset/Contents.json" <<'EOF'
{
  "images" : [
    {
      "filename" : "icon.png",
      "idiom" : "universal",
      "platform" : "ios",
      "size" : "1024x1024"
    }
  ],
  "info" : {
    "author" : "xcode",
    "version" : 1
  }
}
EOF
  sips -z 300 300 "$assets/$set.appiconset/icon.png" --out "$assets/IconArt-$name.imageset/art.png" >/dev/null
  cat >"$assets/IconArt-$name.imageset/Contents.json" <<'EOF'
{
  "images" : [
    {
      "filename" : "art.png",
      "idiom" : "universal"
    }
  ],
  "info" : {
    "author" : "xcode",
    "version" : 1
  }
}
EOF
done
echo "wrote the icons in $assets"
