#!/usr/bin/env bash
set -euo pipefail

# Turnkey Android APK builder for MetroDeck (Tauri v2 + Vue 3)
# Usage:
#   ./scripts/android-build.sh                 # Debug arm64-v8a APK
#   ./scripts/android-build.sh --release       # Release arm64-v8a APK
#   ./scripts/android-build.sh --all-abis      # Debug arm64-v8a + x86_64 (emulator) APK

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ANDROID_DIR="$ROOT_DIR/src-tauri/gen/android"

MODE="debug"
ALL_ABIS=false
SKIP_WEB=false

for arg in "$@"; do
  case "$arg" in
    --release) MODE="release" ;;
    --all-abis) ALL_ABIS=true ;;
    --skip-web) SKIP_WEB=true ;;
    *) echo "Unknown flag: $arg" >&2; exit 1 ;;
  esac
done

# Auto-detect JDK 17/21 if JAVA_HOME is missing or points to JDK > 21 (e.g. JDK 25) or < 17
NEED_JDK=false
if [[ -z "${JAVA_HOME:-}" ]] || [[ ! -x "${JAVA_HOME}/bin/java" ]]; then
  NEED_JDK=true
else
  JAVA_MAJOR="$("${JAVA_HOME}/bin/java" -version 2>&1 | head -n 1 | sed -E 's/.*"([0-9]+)\..*/\1/')"
  if [[ "${JAVA_MAJOR:-0}" -lt 17 ]] || [[ "${JAVA_MAJOR:-99}" -gt 21 ]]; then
    NEED_JDK=true
  fi
fi
if [[ "$NEED_JDK" == "true" ]]; then
  for candidate in "$HOME/.gradle/jdks/"*21* /usr/lib/jvm/*21* /usr/lib/jvm/*17*; do
    if [[ -d "$candidate" ]] && [[ -x "$candidate/bin/java" ]]; then
      export JAVA_HOME="$candidate"
      break
    fi
  done
fi

# Auto-detect Android NDK
if [[ -z "${NDK_HOME:-}" ]]; then
  NDK_CANDIDATE="$(ls -d "$HOME/Android/android-ndk-"* "$HOME/Android/Sdk/ndk/"* 2>/dev/null | head -n 1 || true)"
  if [[ -n "$NDK_CANDIDATE" ]]; then
    export NDK_HOME="$NDK_CANDIDATE"
  fi
fi

# Auto-detect Linux Android SDK
if [[ -z "${ANDROID_HOME:-}" ]]; then
  if [[ -d "$HOME/Android/Sdk" ]]; then
    export ANDROID_HOME="$HOME/Android/Sdk"
  elif [[ -d "$HOME/Android/Sdk" ]]; then
    export ANDROID_HOME="$HOME/Android/Sdk"
  fi
fi

if [[ -z "${NDK_HOME:-}" ]] || [[ ! -d "$NDK_HOME" ]]; then
  echo "ERROR: NDK_HOME not found. Set NDK_HOME to your Android NDK path." >&2
  exit 1
fi

TOOLCHAIN="$NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin"
if [[ ! -d "$TOOLCHAIN" ]]; then
  echo "ERROR: NDK LLVM toolchain not found at $TOOLCHAIN" >&2
  exit 1
fi

# Prefer rustc >= 1.92 (required by tauri 2.13); fall back to +nightly if default stable is older
CARGO_TOOLCHAIN=""
RUSTC_MINOR="$(rustc --version | sed -E 's/rustc [0-9]+\.([0-9]+)\..*/\1/')"
if [[ "${RUSTC_MINOR:-0}" -lt 92 ]]; then
  CARGO_TOOLCHAIN="+nightly"
fi

echo "==> [1/4] Building Vue 3 + TypeScript frontend bundle..."
if [[ "$SKIP_WEB" == "false" ]]; then
  (cd "$ROOT_DIR" && npm run build)
fi

build_abi() {
  local RUST_TARGET="$1"
  local ABI_DIR="$2"
  local CLANG_PREFIX="$3"
  local SYSROOT_TRIPLE="$4"

  echo "==> [2/4] Cross-compiling Rust Tauri library ($RUST_TARGET · $MODE)..."
  local CARGO_FLAGS=(--target "$RUST_TARGET" --lib --features tauri/custom-protocol)
  if [[ "$MODE" == "release" ]]; then
    CARGO_FLAGS+=(--release)
  fi

  local ENV_TARGET="${RUST_TARGET//-/_}"
  local ENV_TARGET_UPPER="${ENV_TARGET^^}"

  (
    cd "$ROOT_DIR/src-tauri"
    env \
      TAURI_ANDROID_PROJECT_PATH="$ANDROID_DIR" \
      WRY_ANDROID_PACKAGE="dev.metrodeck.app" \
      WRY_ANDROID_LIBRARY="metrodeck_app_lib" \
      WRY_ANDROID_KOTLIN_FILES_OUT_DIR="$ANDROID_DIR/app/src/main/java/dev/metrodeck/app" \
      "CC_${ENV_TARGET}=$TOOLCHAIN/${CLANG_PREFIX}24-clang" \
      "CXX_${ENV_TARGET}=$TOOLCHAIN/${CLANG_PREFIX}24-clang++" \
      "AR_${ENV_TARGET}=$TOOLCHAIN/llvm-ar" \
      "CARGO_TARGET_${ENV_TARGET_UPPER}_LINKER=$TOOLCHAIN/${CLANG_PREFIX}24-clang" \
      "CARGO_TARGET_${ENV_TARGET_UPPER}_RUSTFLAGS=-C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,-z,common-page-size=16384" \
      cargo ${CARGO_TOOLCHAIN} build "${CARGO_FLAGS[@]}"
  )

  local TARGET_ROOT="${CARGO_TARGET_DIR:-$ROOT_DIR/src-tauri/target}"
  local SO_SRC="$TARGET_ROOT/$RUST_TARGET/$MODE/libmetrodeck_app_lib.so"
  local JNI_DEST="$ANDROID_DIR/app/src/main/jniLibs/$ABI_DIR"
  mkdir -p "$JNI_DEST"
  cp "$SO_SRC" "$JNI_DEST/libmetrodeck_app_lib.so"
  cp "$NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/sysroot/usr/lib/$SYSROOT_TRIPLE/libc++_shared.so" \
     "$JNI_DEST/libc++_shared.so"
}

build_abi "aarch64-linux-android" "arm64-v8a" "aarch64-linux-android" "aarch64-linux-android"
if [[ "$ALL_ABIS" == "true" ]]; then
  build_abi "x86_64-linux-android" "x86_64" "x86_64-linux-android" "x86_64-linux-android"
fi

echo "==> [3/4] Assembling Android APK via Gradle ($MODE)..."
GRADLE_TASK="assembleDebug"
APK_SUBPATH="debug/app-debug.apk"
if [[ "$MODE" == "release" ]]; then
  GRADLE_TASK="assembleRelease"
  APK_SUBPATH="release/app-release-unsigned.apk"
fi

(
  cd "$ANDROID_DIR"
  chmod +x ./gradlew
  ./gradlew "$GRADLE_TASK"
)

APK_PATH="$ANDROID_DIR/app/build/outputs/apk/$APK_SUBPATH"
echo "==> [4/4] Android APK ready:"
ls -lh "$APK_PATH"
