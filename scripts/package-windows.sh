#!/bin/sh
# Build the Windows x64 release zip in build/: Halicarnassus-windows-x86_64.zip,
# laid out as scripts/package-linux.sh's tarball (the app finds its plugins
# from its own path: builtin_root in src/plugins/manager.rs). Release-mode with
# HAL_RELEASE_VERSION=X.Y.Z (as .github/workflows/release.yml does), else a
# build from source.
#
# Layout, under halicarnassus/:
#   bin/halicarnassus.exe, bin/hal.exe
#   share/halicarnassus/plugins/   plugin sources and their prebuilt .wasm
#   VERSION
# No Rust toolchain is needed to run it: unzip and start
# halicarnassus\bin\halicarnassus.exe.
#
# On Windows (Git Bash, as in CI) it's a real release build. On a Mac it
# cross-compiles with scripts/check-windows.sh, for testing only: GPUI
# precompiles its shaders with fxc.exe only on a Windows host, so from the Mac
# they're compiled at run time, which needs debug assertions on (and so a
# console window opens beside the app), and from the path they're built at.
# Prints the zip's path last.
set -eu
# A failed tar in the copy below fails the script.
set -o pipefail
cd "$(dirname "$0")/.."
root=build/windows
zip=build/Halicarnassus-windows-x86_64.zip
# Nothing from an earlier run is left to pass for this one's, if it fails.
rm -rf "$root" "$zip"
case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*)
    # .cargo/config.toml links the C runtime statically.
    cargo build --release --bin halicarnassus --bin hal
    exes=${CARGO_TARGET_DIR:-target}/release
    ;;
  *)
    CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true scripts/check-windows.sh --build --release
    exes=${CARGO_TARGET_DIR:-target/windows}/x86_64-pc-windows-msvc/release
    ;;
esac
# The UI: every built-in plugin as a WebAssembly component, into
# plugins/target whatever CARGO_TARGET_DIR says.
env -u CARGO_TARGET_DIR cargo build --release --target wasm32-wasip2 --manifest-path plugins/Cargo.toml
built=target/wasm32-wasip2/release
wasm=plugins/$built
out=$root/halicarnassus
mkdir -p "$out/bin" "$out/share/halicarnassus/plugins/$built"
cp "$exes/halicarnassus.exe" "$exes/hal.exe" "$out/bin/"
share="$out/share/halicarnassus"
# tar keeps modification times (rsync isn't in Git Bash).
tar -C plugins --exclude=target --exclude=.DS_Store -cf - . | tar -C "$share/plugins" -xf -
# After the sources, so the prebuilt components stay newer than them.
cp "$wasm"/*.wasm "$share/plugins/$built/"
# Every plugin's component in the package, or no zip: one missing would leave the app
# without that part of its window.
for manifest in plugins/*/Cargo.toml; do
  name=${manifest#plugins/}
  name=${name%/Cargo.toml}
  [ "$name" = sdk ] && continue
  file=$share/plugins/$built/$(printf '%s' "$name" | tr - _).wasm
  if [ ! -f "$file" ]; then
    echo "No $file: the plugin $name didn't build, or wasn't copied." >&2
    exit 1
  fi
done
# As build.rs names it: the release's, else Cargo.toml's.
version=${HAL_RELEASE_VERSION:-$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)}
printf '%s\n' "$version" > "$out/VERSION"
if command -v zip > /dev/null; then
  (cd "$root" && zip -qr "../${zip#build/}" halicarnassus)
else
  # GitHub's Windows runners have 7-Zip, not zip.
  (cd "$root" && 7z a -tzip -bso0 "../${zip#build/}" halicarnassus)
fi
echo "$zip"
