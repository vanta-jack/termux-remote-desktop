#!/usr/bin/env bash
# Cross-build from a Linux x86-64 host for Android 11 or newer.
set -euo pipefail
cd "$(dirname "$0")/.."

arch=${1:-aarch64}
case "$arch" in
    aarch64) abi=arm64-v8a ;;
    x86_64) abi=x86_64 ;;
    *) echo "Usage: $0 [aarch64|x86_64] [--loopback]" >&2; exit 2 ;;
esac
features=()
case "${2:-}" in
    --loopback) features=(--features loopback) ;;
    "") ;;
    *) echo "Unknown build option: $2" >&2; exit 2 ;;
esac

export ANDROID_NDK="${ANDROID_NDK_HOME:-${ANDROID_NDK:?Set ANDROID_NDK_HOME}}"
toolchain="$ANDROID_NDK/toolchains/llvm/prebuilt/linux-x86_64"
target="$arch-linux-android"
cc="$toolchain/bin/${target}30-clang"
if [[ ! -x "$cc" ]]; then
    echo "Missing NDK compiler $cc" >&2
    exit 1
fi
export PATH="$toolchain/bin:$PATH"
export "CARGO_TARGET_${arch^^}_LINUX_ANDROID_LINKER=$cc"
export "CC_${arch}_linux_android=$cc"
export "CXX_${arch}_linux_android=$cc++"
export "AR_${arch}_linux_android=$toolchain/bin/llvm-ar"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/streamer/target}"
output="$PWD/build/$arch"
mkdir -p "$output"

# vnrit-libyuv builds C/C++ with CMake, then generates Rust bindings with libclang.
export CMAKE_TOOLCHAIN_FILE="$output/toolchain.cmake"
# Build the target's Opus from source even on a host with libopus-dev.
export LIBOPUS_STATIC=1 LIBOPUS_NO_PKG=1
cat > "$CMAKE_TOOLCHAIN_FILE" <<EOF
set(ANDROID_ABI "$abi")
set(ANDROID_PLATFORM android-30)
include("$ANDROID_NDK/build/cmake/android.toolchain.cmake")
EOF
resource_dir=$("$cc" -print-resource-dir)
export BINDGEN_EXTRA_CLANG_ARGS="--target=${target}30 --sysroot=$toolchain/sysroot -isystem $resource_dir/include -isystem $toolchain/sysroot/usr/include/$target"
cargo build --locked --release --manifest-path streamer/Cargo.toml --target "$target" "${features[@]}"
install -m 755 "$CARGO_TARGET_DIR/$target/release/trd-streamer" "$output/"
if [[ ${#features[@]} -gt 0 ]]; then
    install -m 755 "$CARGO_TARGET_DIR/$target/release/trd-monitor" "$output/"
fi
