#!/bin/sh
# Build Halicarnassus.app (scripts/bundle.sh) and install it in /Applications,
# where Spotlight and Launchpad find it. Refuses while the installed app is
# running: quit it first (other threads may be working in it).
set -eu
cd "$(dirname "$0")/.."
dest=/Applications/Halicarnassus.app
if pgrep -f "$dest/Contents/MacOS/halicarnassus" >/dev/null; then
    echo "Halicarnassus is running from $dest; quit it first." >&2
    exit 1
fi
./scripts/bundle.sh
# Swap in the new copy whole, so a half-copied app is never left in place.
tmp="/Applications/.Halicarnassus.app.new"
rm -rf "$tmp"
cp -R target/release/Halicarnassus.app "$tmp"
rm -rf "$dest"
mv "$tmp" "$dest"
# Tell Launch Services (and so Spotlight) about the new build.
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$dest" || true
echo "installed $dest"
