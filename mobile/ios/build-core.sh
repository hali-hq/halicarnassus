#!/bin/bash
# Builds the Rust core (mobile/core) for iOS and the Simulator, generates its
# Swift bindings with the core's own uniffi-bindgen, and packages the static
# libraries as an XCFramework. The iOS counterpart of Gradle's `cargoNdk` and
# `uniffiBindgen` tasks.
#
# Output, all under mobile/ios/build/core (gitignored):
#   HalCore.xcframework   libhal_mobile_core.a per platform, with the C header
#                         and the `HalCoreFFI` module map
#   HalCore.swift         the bindings, compiled into the app
#
# The Xcode project runs it before every build. Cargo does the caching, and
# the outputs are only replaced when they changed, so with no Rust changes it
# takes a second or two and Xcode recompiles nothing.
#
# Usage: build-core.sh [--debug | --release]
#
# The profile: cargo's dev profile for Xcode's Debug configuration (a clean
# build takes seconds, not the release profile's fat LTO, ~30 s a target),
# release for anything else. Run by hand, release unless --debug.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
core="$(cd "$here/../core" && pwd)"
out="$here/build/core"

case "${1:-}" in
    --debug) debug=true ;;
    --release) debug=false ;;
    "") [[ "${CONFIGURATION:-}" == "Debug" ]] && debug=true || debug=false ;;
    *) echo "usage: $0 [--debug | --release]" >&2; exit 2 ;;
esac
if $debug; then
    profile=dev
    profile_dir=debug
else
    profile=release
    profile_dir=release
fi

# Run from an Xcode build phase, the environment is set up for the app's SDK
# (SDKROOT, deployment targets, Xcode's own toolchain paths). Cargo compiles
# build scripts for the Mac too, and those would pick that SDK up and fail to
# link, so start from a clean slate and let cargo and rustc find their own.
for var in SDKROOT PLATFORM_NAME IPHONEOS_DEPLOYMENT_TARGET MACOSX_DEPLOYMENT_TARGET \
    TARGETED_DEVICE_FAMILY LD_RUNPATH_SEARCH_PATHS LIBRARY_PATH CPATH ARCHS; do
    unset "$var"
done
# Xcode's PATH lacks rustup's.
export PATH="$HOME/.cargo/bin:$PATH"
# The app's minimum: objects built for older iOS link without warnings.
export IPHONEOS_DEPLOYMENT_TARGET=18.0

targets=(aarch64-apple-ios aarch64-apple-ios-sim)
target_dir="$(cd "$core" && cargo metadata --format-version 1 --no-deps \
    | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"

cd "$core"
# Only the static library: Cargo.toml's crate-types are Android's and the tests'.
for target in "${targets[@]}"; do
    cargo rustc --profile "$profile" --target "$target" -p hal-mobile-core --lib \
        --crate-type staticlib
done

lib() { echo "$target_dir/$1/$profile_dir/libhal_mobile_core.a"; }

# Generate into a scratch dir, then move into place only what changed: a
# rewritten HalCore.swift would make Xcode recompile the app every time.
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
cargo run -q -p uniffi-bindgen -- generate \
    --library "$(lib aarch64-apple-ios-sim)" --language swift --out-dir "$scratch/gen"

mkdir -p "$out"
if ! cmp -s "$scratch/gen/HalCore.swift" "$out/HalCore.swift"; then
    cp "$scratch/gen/HalCore.swift" "$out/HalCore.swift"
fi

# The headers go in a folder of their own, so the module map Xcode copies into
# the build's include dir can't collide with another library's.
headers="$scratch/headers/HalCoreFFI"
mkdir -p "$headers"
cp "$scratch/gen/HalCoreFFI.h" "$headers/"
cp "$scratch/gen/HalCoreFFI.modulemap" "$headers/module.modulemap"

# Repackage when a library or a header is newer than the framework.
stamp="$out/HalCore.xcframework/Info.plist"
stale=false
if [[ ! -f "$stamp" || "$(cat "$out/profile" 2>/dev/null)" != "$profile" ]]; then
    stale=true
else
    for target in "${targets[@]}"; do
        [[ "$(lib "$target")" -nt "$stamp" ]] && stale=true
    done
    while IFS= read -r file; do
        cmp -s "$file" "$headers/$(basename "$file")" || stale=true
    done < <(find "$out/HalCore.xcframework" -path '*/HalCoreFFI/*' -type f)
fi
if $stale; then
    rm -rf "$out/HalCore.xcframework"
    args=()
    for target in "${targets[@]}"; do
        args+=(-library "$(lib "$target")" -headers "$scratch/headers")
    done
    xcodebuild -create-xcframework "${args[@]}" -output "$out/HalCore.xcframework" >/dev/null
    echo "$profile" > "$out/profile"
    echo "build-core: packaged $out/HalCore.xcframework ($profile)"
else
    echo "build-core: up to date ($profile)"
fi
