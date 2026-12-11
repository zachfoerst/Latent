#!/usr/bin/env bash
# Configure and build the Latent desktop shell.
#
# Prerequisites (see README.md):
#   brew install libraw little-cms2 qtbase cmake ninja
#   a Rust toolchain (cargo) on PATH
#
# The script always runs one build at a time and leaves no background processes behind.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
BUILD="$HERE/build"

BUILD_TYPE="${1:-Release}"

echo "==> Building the Rust core (latent-capi staticlib)"
(cd "$REPO" && cargo build --release -p latent-capi)

echo "==> Configuring the Qt shell ($BUILD_TYPE)"
cmake -S "$HERE" -B "$BUILD" -G Ninja \
    -DCMAKE_BUILD_TYPE="$BUILD_TYPE" \
    -DCMAKE_PREFIX_PATH="${CMAKE_PREFIX_PATH:-/opt/homebrew/opt/qtbase}"

echo "==> Building"
cmake --build "$BUILD" --parallel 1

echo
echo "Built: $BUILD/Latent.app"
echo "Run:   $BUILD/Latent.app/Contents/MacOS/Latent"
