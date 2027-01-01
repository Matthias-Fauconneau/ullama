#!/usr/bin/env bash

# Build, package, sign, and optionally install/launch Ullama on Android.
#
# Usage:
#   ./run-android.sh                # Build release, install, and launch
#   ./run-android.sh --build-only   # Build signed release APK only (no adb needed)
#   ./run-android.sh --no-launch    # Build release and install, do not launch
#   ./run-android.sh --debug        # Use the debug profile instead (slow; avoid on phone)
#
# Environment:
#   ANDROID_HOME          Android SDK root (default: /opt/android-sdk)
#   ANDROID_NDK_ROOT      Android NDK root (default: $ANDROID_HOME/ndk/27.2.12479018)
#   RUSTUP_TOOLCHAIN      Rust toolchain override (default: gentoo)
#   ADB_TARGET            Install only on this adb serial (default: all authorized devices)
#   ADB_INSTALL_TIMEOUT   Seconds allowed per `adb install` (default: 30)
#   ADB_LAUNCH_TIMEOUT    Seconds allowed per `adb shell am start` (default: 10)
#   ULLAMA_VERSION_CODE   Android versionCode (default: current unix timestamp)
#   ULLAMA_VERSION_NAME   Android versionName (default: <crate-version>-local)
#   ULLAMA_SIGNING_ENV    Signing config file (default: ~/.config/ullama/signing.env)
#   ANDROID_KEYSTORE_PATH Release keystore path (default: ~/ullama-release.jks)
#   ANDROID_KEY_ALIAS     Release key alias (default: ullama)
#   ANDROID_KEYSTORE_PASSWORD / ANDROID_KEY_PASSWORD
#                         Release signing passwords; used when set or present in
#                         ULLAMA_SIGNING_ENV. Otherwise falls back to the debug
#                         keystore ~/.android/debug.keystore (pass: android).
#
# PATH must provide cargo/rustc, javac, python3, and adb.
# Output APK: target/release/apk/ullama.apk (or target/debug/apk/ullama.apk with --debug).

set -euo pipefail

build_only=false
launch_app=true
profile="release"
cargo_profile_args=(--release)
debuggable="false"
for arg in "$@"; do
    case "$arg" in
        --build-only)
            build_only=true
            ;;
        --no-launch)
            launch_app=false
            ;;
        --debug)
            profile="debug"
            cargo_profile_args=()
            debuggable="true"
            ;;
        --help|-h)
            awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } /^[[:space:]]*$/ { next } { exit }' "$0"
            exit 0
            ;;
        *)
            echo "Unknown option: $arg" >&2
            exit 1
            ;;
    esac
done

export ANDROID_HOME="${ANDROID_HOME:-/opt/android-sdk}"
export ANDROID_NDK_ROOT="${ANDROID_NDK_ROOT:-$ANDROID_HOME/ndk/27.2.12479018}"
export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-gentoo}"

BUILD_TOOLS="$ANDROID_HOME/build-tools/34.0.0"
ANDROID_JAR="$ANDROID_HOME/platforms/android-34/android.jar"
NDK_BIN="$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin"

# Use direct JDK binaries to avoid Gentoo java-config wrapper overhead
JAVAC="${JAVAC:-/opt/openjdk-bin-27.0.1.1_p4/bin/javac}"
[[ -x "$JAVAC" ]] || JAVAC="$(command -v javac)"
JAVA="${JAVA:-/opt/openjdk-bin-27.0.1.1_p4/bin/java}"
[[ -x "$JAVA" ]] || JAVA="$(command -v java)"

export PATH="$NDK_BIN:$PATH"

CLASSES_DIR="target/java-classes"
DEX_DIR="target/java-dex"
APK_DIR="target/apk_${profile}_build"
OUT_DIR="target/$profile/apk"
OUT_APK="$OUT_DIR/ullama.apk"
UNSIGNED_APK="$APK_DIR/unsigned.apk"
ALIGNED_APK="$APK_DIR/aligned.apk"
MANIFEST="$APK_DIR/AndroidManifest.xml"
SIGNING_ENV="${ULLAMA_SIGNING_ENV:-$HOME/.config/ullama/signing.env}"
if [[ -f "$SIGNING_ENV" ]]; then
    set -a
    # shellcheck source=/dev/null
    source "$SIGNING_ENV"
    set +a
fi

sign_args=()
if [[ -n "${ANDROID_KEYSTORE_PASSWORD:-}" || -n "${ANDROID_KEY_PASSWORD:-}" ]]; then
    : "${ANDROID_KEYSTORE_PASSWORD:?ANDROID_KEYSTORE_PASSWORD must be set for release signing}"
    : "${ANDROID_KEY_PASSWORD:?ANDROID_KEY_PASSWORD must be set for release signing}"
    SIGN_KEYSTORE="${ANDROID_KEYSTORE_PATH:-$HOME/ullama-release.jks}"
    SIGN_ALIAS="${ANDROID_KEY_ALIAS:-ullama}"
    if [[ ! -f "$SIGN_KEYSTORE" ]]; then
        echo "Release keystore not found: $SIGN_KEYSTORE" >&2
        exit 1
    fi
    sign_args+=(--ks-key-alias "$SIGN_ALIAS")
    sign_args+=(--ks-pass "env:ANDROID_KEYSTORE_PASSWORD")
    sign_args+=(--key-pass "env:ANDROID_KEY_PASSWORD")
    export ANDROID_KEYSTORE_PASSWORD ANDROID_KEY_PASSWORD
else
    SIGN_KEYSTORE="${HOME}/.android/debug.keystore"
    sign_args+=(--ks-pass pass:android --key-pass pass:android)
fi

VERSION_CODE="${ULLAMA_VERSION_CODE:-$(date +%s)}"
CARGO_VERSION="$(sed -nE 's/^version = "([^"]+)"/\1/p' Cargo.toml | head -n1)"
VERSION_NAME="${ULLAMA_VERSION_NAME:-${CARGO_VERSION}-local}"

mkdir -p "$CLASSES_DIR" "$DEX_DIR" "$OUT_DIR"

# Cache Java classes/dex: only rebuild if Java sources changed
JAVA_SOURCES=(
    java/io/github/matthias_fauconneau/ullama/UllamaActivity.java
    java/io/github/matthias_fauconneau/ullama/UllamaDocumentsProvider.java
)
JAVA_CHANGED=false
if [[ ! -f "$DEX_DIR/classes.dex" ]]; then
    JAVA_CHANGED=true
else
    for src in "${JAVA_SOURCES[@]}"; do
        if [[ "$src" -nt "$DEX_DIR/classes.dex" ]]; then
            JAVA_CHANGED=true
            break
        fi
    done
fi

if [[ "$JAVA_CHANGED" == true ]]; then
    echo "Java sources changed, rebuilding classes.dex..."
    rm -rf "$CLASSES_DIR"/* "$DEX_DIR"/* "$APK_DIR"
    mkdir -p "$APK_DIR/lib/arm64-v8a"
    
    "$JAVAC" --release 8 -cp "$ANDROID_JAR" -d "$CLASSES_DIR" \
        java/io/github/matthias_fauconneau/ullama/UllamaActivity.java \
        java/io/github/matthias_fauconneau/ullama/UllamaDocumentsProvider.java
    
    # Call d8.jar directly with system java to avoid Gentoo java-config wrapper overhead
    "$JAVA" -Xmx2G -cp "$BUILD_TOOLS/lib/d8.jar" com.android.tools.r8.D8 \
        --lib "$ANDROID_JAR" --output "$DEX_DIR" \
        $(find "$CLASSES_DIR" -name '*.class')
else
    echo "Using cached classes.dex"
    mkdir -p "$APK_DIR/lib/arm64-v8a"
fi

# Keep this toolchain/env/rustflags aligned with CI (.github/workflows/android-apk.yml)
# and AGENTS.md so release artifacts are shared instead of recompiling.
CC_aarch64_linux_android=aarch64-linux-android24-clang \
CXX_aarch64_linux_android=aarch64-linux-android24-clang++ \
AR_aarch64_linux_android=llvm-ar \
RANLIB_aarch64_linux_android=llvm-ranlib \
CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=aarch64-linux-android24-clang \
RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384" \
    cargo build "${cargo_profile_args[@]}" --target aarch64-linux-android --lib

cp "target/aarch64-linux-android/$profile/libullama.so" "$APK_DIR/lib/arm64-v8a/libullama.so"
"$NDK_BIN/llvm-strip" --strip-unneeded "$APK_DIR/lib/arm64-v8a/libullama.so"

ULLAMA_VERSION_CODE="$VERSION_CODE" \
ULLAMA_VERSION_NAME="$VERSION_NAME" \
ULLAMA_DEBUGGABLE="$debuggable" \
    python3 scripts/gen-manifest.py "$MANIFEST"

"$BUILD_TOOLS/aapt2" compile --dir res -o "$APK_DIR/res.zip"
"$BUILD_TOOLS/aapt2" link -o "$UNSIGNED_APK" \
    --manifest "$MANIFEST" \
    -I "$ANDROID_JAR" \
    "$APK_DIR/res.zip"

python3 scripts/package-apk.py \
    "$UNSIGNED_APK" \
    "$DEX_DIR/classes.dex" \
    "$APK_DIR/lib/arm64-v8a/libullama.so"

"$BUILD_TOOLS/zipalign" -f -p 4 "$UNSIGNED_APK" "$ALIGNED_APK"

if [[ "$build_only" == true ]]; then
    # --build-only: copy aligned APK as output (unsigned), host will sign with release keystore
    cp "$ALIGNED_APK" "$OUT_APK"
    echo "Built aligned APK (unsigned): $OUT_APK"
    echo "Run ./scripts/sign-release.sh on host to sign with release keystore"
else
    # Full install: sign with debug keystore
    # Call apksigner.jar directly with system java to avoid Gentoo java-config wrapper overhead
    "$JAVA" -Xmx1024M -jar "$BUILD_TOOLS/lib/apksigner.jar" sign \
        --ks "$SIGN_KEYSTORE" \
        "${sign_args[@]}" \
        --out "$OUT_APK" \
        "$ALIGNED_APK"
    echo "Built signed APK: $OUT_APK"
fi

if [[ "$build_only" == true ]]; then
    # Write sentinel for host-side auto-sign watcher
    touch "$OUT_DIR/.sign-now"
    exit 0
fi

ADB_INSTALL_TIMEOUT="${ADB_INSTALL_TIMEOUT:-30}"
ADB_LAUNCH_TIMEOUT="${ADB_LAUNCH_TIMEOUT:-10}"

if [[ -n "${ADB_TARGET:-}" ]]; then
    adb_targets=("$ADB_TARGET")
else
    mapfile -t adb_targets < <(
        timeout -k 2s 10s adb devices 2>/dev/null | awk '$2 == "device" { print $1 }'
    )
fi

if [[ ${#adb_targets[@]} -eq 0 ]]; then
    echo "No authorized adb devices found." >&2
    exit 1
fi

install_failures=0
for adb_target in "${adb_targets[@]}"; do
    echo "Installing to $adb_target..."
    if ! timeout -k 2s "$ADB_INSTALL_TIMEOUT" adb -s "$adb_target" install -r "$OUT_APK"; then
        echo "Install failed or timed out on $adb_target after ${ADB_INSTALL_TIMEOUT}s." >&2
        echo "If the signature does not match the installed app, uninstall it first (loses app data): adb -s $adb_target uninstall io.github.matthias_fauconneau.ullama" >&2
        install_failures=$((install_failures + 1))
        continue
    fi
    if [[ "$launch_app" == true ]]; then
        if ! timeout -k 2s "$ADB_LAUNCH_TIMEOUT" adb -s "$adb_target" shell am start \
            -n io.github.matthias_fauconneau.ullama/.UllamaActivity; then
            echo "Launch failed or timed out on $adb_target after ${ADB_LAUNCH_TIMEOUT}s." >&2
            install_failures=$((install_failures + 1))
        fi
    fi
done

if [[ "$install_failures" -gt 0 ]]; then
    exit 1
fi
