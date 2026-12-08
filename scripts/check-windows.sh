#!/bin/sh
# Check (or with --build, build) the host for Windows x64 from this Mac, with
# warnings as errors as CI does (.github/workflows/windows.yml). Arguments
# after --build go to cargo (--release).
#
# Needs cargo-xwin (`cargo install cargo-xwin`, which downloads the MSVC
# libraries on first use), Homebrew's llvm and lld, and the target
# (`rustup target add x86_64-pc-windows-msvc`). turso's build script runs
# `rc.exe`: llvm-rc stands in for it.
set -eu
cd "$(dirname "$0")/.."
mode=check
if [ "${1:-}" = --build ]; then
  mode=build
  shift
fi
shim=${TMPDIR:-/tmp}/hal-xwin-bin
mkdir -p "$shim"
ln -sf /opt/homebrew/opt/llvm/bin/llvm-rc "$shim/rc.exe"
export PATH="$shim:/opt/homebrew/opt/llvm/bin:/opt/homebrew/opt/lld/bin:$PATH"
# Its own target folder: the flags differ from the Mac build's.
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-target/windows}
# RUSTFLAGS replaces .cargo/config.toml's, so the static C runtime is here too.
RUSTFLAGS="-D warnings -C target-feature=+crt-static" cargo xwin "$mode" --target x86_64-pc-windows-msvc --bins "$@"
