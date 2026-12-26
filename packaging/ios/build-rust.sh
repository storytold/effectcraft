#!/bin/sh
# Xcode build phase: builds the Rust executable and puts it in the app bundle.
# EFFECTCRAFT_CARGO_FEATURES and EFFECTCRAFT_CARGO_CONFIG come from Local.xcconfig (Config.xcconfig).
set -eu
repo=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
# Xcode doesn't read the shell's profile: rustup's own folder, then Homebrew's.
export PATH="$HOME/.cargo/bin:/opt/homebrew/opt/rustup/bin:/usr/local/opt/rustup/bin:$PATH"
case "$PLATFORM_NAME" in
    iphoneos) target=aarch64-apple-ios ;;
    iphonesimulator) target=aarch64-apple-ios-sim ;;
    *) echo "error: build for iOS or the iOS simulator" >&2; exit 1 ;;
esac
# Build scripts and proc macros are built for the Mac, not with the iOS SDK Xcode selected.
unset SDKROOT
export IPHONEOS_DEPLOYMENT_TARGET
set -- build -p effectcraft-ios --target "$target"
profile=debug
if [ "$CONFIGURATION" = Release ]; then
    set -- "$@" --release
    profile=release
fi
[ -z "${EFFECTCRAFT_CARGO_FEATURES:-}" ] || set -- "$@" --features "$EFFECTCRAFT_CARGO_FEATURES"
if [ -n "${EFFECTCRAFT_CARGO_CONFIG:-}" ]; then
    # Its patches resolve to other sources than Cargo.lock has: it names a lockfile of its own.
    set -- "$@" --config "$EFFECTCRAFT_CARGO_CONFIG"
else
    set -- "$@" --locked
fi
cd "$repo"
cargo "$@"
mkdir -p "$TARGET_BUILD_DIR/$EXECUTABLE_FOLDER_PATH"
cp "${CARGO_TARGET_DIR:-target}/$target/$profile/effectcraft-ios" "$TARGET_BUILD_DIR/$EXECUTABLE_PATH"
