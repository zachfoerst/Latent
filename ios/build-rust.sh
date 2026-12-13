#!/bin/sh
# Build the Rust core (crates/latent-mobile) for iOS and package it as
# ios/build/LatentCore.xcframework (device arm64 + simulator arm64).
#
# Requires rustup with the iOS targets (Homebrew's `rust` formula ships macOS std only):
#   brew install rustup
#   /opt/homebrew/opt/rustup/bin/rustup toolchain install 1.100.0 --profile minimal \
#       --target aarch64-apple-ios --target aarch64-apple-ios-sim
set -eu
cd "$(dirname "$0")/.."
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
TOOLCHAIN="${LATENT_RUST_TOOLCHAIN:-1.100.0}"
PROFILE="${LATENT_RUST_PROFILE:-release}"
export CARGO_TARGET_DIR="$PWD/target/ios"
export IPHONEOS_DEPLOYMENT_TARGET=17.0
# Rust's LLVM is newer than Apple's linker's: LTO would leave LLVM bitcode inside the static
# library that Xcode's ld cannot read ("Not an int attribute"). Emit plain machine code.
export CARGO_PROFILE_RELEASE_LTO=false
export CARGO_PROFILE_RELEASE_DEBUG=0
export RUSTFLAGS="${RUSTFLAGS:-} -C embed-bitcode=no"

for t in aarch64-apple-ios aarch64-apple-ios-sim; do
    echo "== cargo build -p latent-mobile --target $t ($PROFILE)"
    rustup run "$TOOLCHAIN" cargo build -p latent-mobile --target "$t" --profile "$PROFILE"
done

OUT="$PWD/ios/build"
rm -rf "$OUT/LatentCore.xcframework"
mkdir -p "$OUT"
xcodebuild -create-xcframework \
    -library "$CARGO_TARGET_DIR/aarch64-apple-ios/$PROFILE/liblatent_mobile.a" -headers "$PWD/ios/LatentCore/include" \
    -library "$CARGO_TARGET_DIR/aarch64-apple-ios-sim/$PROFILE/liblatent_mobile.a" -headers "$PWD/ios/LatentCore/include" \
    -output "$OUT/LatentCore.xcframework"
echo "== $OUT/LatentCore.xcframework"
if [ -d "$PWD/mobile/ios" ]; then
    mkdir -p "$PWD/mobile/ios/LatentCore/iphoneos" "$PWD/mobile/ios/LatentCore/iphonesimulator"
    cp "$CARGO_TARGET_DIR/aarch64-apple-ios/$PROFILE/liblatent_mobile.a" "$PWD/mobile/ios/LatentCore/iphoneos/liblatent_mobile.a"
    cp "$CARGO_TARGET_DIR/aarch64-apple-ios-sim/$PROFILE/liblatent_mobile.a" "$PWD/mobile/ios/LatentCore/iphonesimulator/liblatent_mobile.a"
    echo "== Synced static libs to mobile/ios/LatentCore/"
fi
ls -la "$CARGO_TARGET_DIR"/aarch64-apple-ios*/"$PROFILE"/liblatent_mobile.a
