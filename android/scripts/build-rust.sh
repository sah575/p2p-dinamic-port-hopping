#!/bin/sh
# Rust çekirdeğini derler ve Kotlin bağlamalarını üretir (Faz 6.1).
#   $1: Kotlin bağlamalarının yazılacağı klasör
#   $2: Android .so'larının yazılacağı klasör (jniLibs düzeni)
# HOP_ANDROID_ABIS: virgülle ABI listesi (arm64-v8a, x86_64); "none": Android derlemesi yok.
set -eu
gen="$1"; jni="$2"; abis="${HOP_ANDROID_ABIS:-arm64-v8a}"
cargo build -q -p hop-ffi --lib
case "$(uname)" in Darwin) lib=target/debug/libhop_ffi.dylib ;; *) lib=target/debug/libhop_ffi.so ;; esac
cargo run -q -p hop-ffi --features bindgen --bin uniffi-bindgen -- \
  generate --library "$lib" --language kotlin --out-dir "$gen" --no-format
if [ "$abis" != "none" ]; then
  : "${ANDROID_NDK_HOME:=${ANDROID_HOME:-$HOME/Library/Android/sdk}/ndk/30.0.16248370}"
  export ANDROID_NDK_HOME
  targets=""
  for a in $(echo "$abis" | tr ',' ' '); do targets="$targets -t $a"; done
  # shellcheck disable=SC2086
  cargo ndk $targets -P 26 -o "$jni" build -q -p hop-ffi --lib --release
fi
