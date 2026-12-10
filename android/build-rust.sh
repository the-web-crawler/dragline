#!/usr/bin/env bash
# Builds the Rust core for Android and puts libdragline.so where Gradle packages it.
#
#   android/build-rust.sh            # release build, all ABIs
#   android/build-rust.sh debug      # faster, bigger, for development
#   ABIS="x86_64" android/build-rust.sh debug   # just the emulator
#
# Needs: rustup targets aarch64-linux-android x86_64-linux-android armv7-linux-androideabi,
# `cargo install cargo-ndk`, and an NDK (ANDROID_NDK_HOME, or the newest under the SDK).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}"
if [ -z "${ANDROID_NDK_HOME:-}" ]; then
  ANDROID_NDK_HOME="$(ls -d "$SDK"/ndk/* 2>/dev/null | sort -V | tail -1)"
  [ -n "$ANDROID_NDK_HOME" ] || { echo "No NDK found; set ANDROID_NDK_HOME"; exit 1; }
  export ANDROID_NDK_HOME
fi
PROFILE="${1:-release}"
ABIS="${ABIS:-arm64-v8a x86_64 armeabi-v7a}"
OUT="$ROOT/android/app/src/main/jniLibs"
FLAGS=()
[ "$PROFILE" = "release" ] && FLAGS+=(--release)
TARGETS=()
for abi in $ABIS; do TARGETS+=(-t "$abi"); done
cd "$ROOT"
cargo ndk "${TARGETS[@]}" --platform 26 -o "$OUT" build -p dragline-android "${FLAGS[@]}"
ls -la "$OUT"/*/libdragline.so
