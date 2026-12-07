#!/bin/sh
# Build a Linux release tarball in build/: Halicarnassus-linux-<arch>.tar.gz,
# for running the app headless on a server (`halicarnassus --headless`) and
# reaching it from the phone or another computer (docs/linux-server.md).
# Release-mode with HAL_RELEASE_VERSION=X.Y.Z (as .github/workflows/release.yml
# does), else a build from source like scripts/bundle.sh's.
#
# Layout, under halicarnassus/:
#   bin/halicarnassus, bin/hal
#   share/halicarnassus/plugins/       plugin sources and their prebuilt .wasm
#                                      (src/plugins/manager.rs, builtin_root)
#   share/halicarnassus/halicarnassus.service   a systemd user unit
#   VERSION                            the app's version: the updater replaces
#                                      only a folder whose VERSION is its own
#                                      (src/updater.rs, verify_install)
# No Rust toolchain is needed to run it: the plugins ship built, and each
# machine compiles them to native code once, into its data folder.
# Prints the tarball's path last.
set -eu
cd "$(dirname "$0")/.."
case "$(uname -m)" in
  x86_64) arch=x86_64 ;;
  aarch64 | arm64) arch=arm64 ;;
  *) echo "Unsupported architecture $(uname -m)" >&2; exit 1 ;;
esac
cargo build --release --bin halicarnassus --bin hal
# The UI: every built-in plugin as a WebAssembly component (the same on every
# OS: only the host is built per platform).
cargo build --release --target wasm32-wasip2 --manifest-path plugins/Cargo.toml
out=build/halicarnassus
rm -rf "$out"
mkdir -p "$out/bin" "$out/share/halicarnassus/plugins/target/wasm32-wasip2/release"
cp target/release/halicarnassus target/release/hal "$out/bin/"
share="$out/share/halicarnassus"
rsync -a --exclude target --exclude .DS_Store plugins/ "$share/plugins/"
# After the sources, so the prebuilt components stay newer than them.
cp plugins/target/wasm32-wasip2/release/*.wasm "$share/plugins/target/wasm32-wasip2/release/"
cp scripts/linux/halicarnassus.service "$share/"
# As build.rs names it: the release's, else Cargo.toml's.
version=${HAL_RELEASE_VERSION:-$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)}
printf '%s\n' "$version" > "$out/VERSION"
tarball=build/Halicarnassus-linux-$arch.tar.gz
# tar keeps modification times, as the .wasm-newer-than-sources check needs.
tar -C build -czf "$tarball" halicarnassus
echo "$tarball"
