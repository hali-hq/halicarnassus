#!/bin/sh
# Build a folder to copy to a Windows x64 machine and run from, on this Mac:
# build/halicarnassus-windows/, laid out as scripts/package-linux.sh's
# tarball (the app finds its plugins from its own path: builtin_root in
# src/plugins/manager.rs):
#   bin/halicarnassus.exe, bin/hal.exe
#   share/halicarnassus/plugins/   plugin sources and their prebuilt .wasm
#   VERSION
# No Rust toolchain is needed to run it. Start bin\halicarnassus.exe.
# Prints the folder's path last.
set -eu
cd "$(dirname "$0")/.."
target=${CARGO_TARGET_DIR:-target/windows}
# GPUI precompiles its shaders with fxc.exe only when building on Windows;
# from the Mac it must compile them at run time, which it does with debug
# assertions on. So: optimized, with them on (and a console window).
CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true scripts/check-windows.sh --build --release
# Into plugins/target, whatever CARGO_TARGET_DIR says.
env -u CARGO_TARGET_DIR cargo build --release --target wasm32-wasip2 --manifest-path plugins/Cargo.toml
out=build/halicarnassus-windows
rm -rf "$out"
mkdir -p "$out/bin" "$out/share/halicarnassus/plugins/target/wasm32-wasip2/release"
cp "$target/x86_64-pc-windows-msvc/release/halicarnassus.exe" \
  "$target/x86_64-pc-windows-msvc/release/hal.exe" "$out/bin/"
share="$out/share/halicarnassus"
rsync -a --exclude target --exclude .DS_Store plugins/ "$share/plugins/"
# After the sources, so the prebuilt components stay newer than them.
cp plugins/target/wasm32-wasip2/release/*.wasm "$share/plugins/target/wasm32-wasip2/release/"
sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1 > "$out/VERSION"
echo "$out"
