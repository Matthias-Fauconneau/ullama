#!/usr/bin/env bash
set -euo pipefail

# Local release APK builder & signer.
# Expects ~/.config/ullama/signing.env (chmod 600) containing:
#   ANDROID_KEYSTORE_PATH=/home/you/ullama-release.jks   (optional)
#   ANDROID_KEY_ALIAS=ullama                             (optional)
#   ANDROID_KEYSTORE_PASSWORD=...
#   ANDROID_KEY_PASSWORD=...

SIGNING_ENV="${ULLAMA_SIGNING_ENV:-$HOME/.config/ullama/signing.env}"
if [[ ! -f "$SIGNING_ENV" ]]; then
    echo "Missing signing config: $SIGNING_ENV" >&2
    echo "Create it with chmod 600 and set ANDROID_KEYSTORE_PASSWORD and ANDROID_KEY_PASSWORD." >&2
    exit 1
fi

set -a
# shellcheck source=/dev/null
source "$SIGNING_ENV"
set +a

: "${ANDROID_KEYSTORE_PASSWORD:?ANDROID_KEYSTORE_PASSWORD must be set in $SIGNING_ENV}"
: "${ANDROID_KEY_PASSWORD:?ANDROID_KEY_PASSWORD must be set in $SIGNING_ENV}"
KEYSTORE="${ANDROID_KEYSTORE_PATH:-$HOME/ullama-release.jks}"
KEY_ALIAS="${ANDROID_KEY_ALIAS:-ullama}"

if [[ ! -f "$KEYSTORE" ]]; then
    echo "Keystore not found: $KEYSTORE" >&2
    exit 1
fi

export ANDROID_HOME="${ANDROID_HOME:-/opt/android-sdk}"
export ANDROID_NDK_ROOT="${ANDROID_NDK_ROOT:-$ANDROID_HOME/ndk/27.2.12479018}"
NDK_BIN="$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin"
export PATH="$NDK_BIN:$PATH"

BUILD_TOOLS="$ANDROID_HOME/build-tools/34.0.0"
ANDROID_JAR="$ANDROID_HOME/platforms/android-34/android.jar"
CLASSES_DIR="target/java-classes"
DEX_DIR="target/java-dex"
APK_DIR="target/apk_release_build"
OUT_APK="target/release/apk/ullama.apk"
UNSIGNED_APK="$APK_DIR/unsigned.apk"
ALIGNED_APK="$APK_DIR/aligned.apk"

VERSION_CODE="${ULLAMA_VERSION_CODE:-$(date +%s)}"
CARGO_VERSION="$(sed -nE 's/^version = "([^"]+)"/\1/p' Cargo.toml | head -n1)"
VERSION_NAME="${ULLAMA_VERSION_NAME:-${CARGO_VERSION}-local}"

mkdir -p "$CLASSES_DIR" "$DEX_DIR" target/release/apk
rm -rf "$CLASSES_DIR"/* "$DEX_DIR"/* "$APK_DIR"
mkdir -p "$APK_DIR/lib/arm64-v8a"

if command -v javac >/dev/null 2>&1; then
    javac --release 8 -cp "$ANDROID_JAR" -d "$CLASSES_DIR" \
        java/io/github/matthias_fauconneau/ullama/UllamaActivity.java \
        java/io/github/matthias_fauconneau/ullama/UllamaDocumentsProvider.java
    "$BUILD_TOOLS/d8" --lib "$ANDROID_JAR" --output "$DEX_DIR" \
        $(find "$CLASSES_DIR" -name '*.class')
    DEX_PATH="$DEX_DIR/classes.dex"
else
    echo "WARNING: javac not found; reusing classes.dex from ${FALLBACK_APK:-/tmp/ullama-alpha/ullama.apk}." >&2
    python3 - "${FALLBACK_APK:-/tmp/ullama-alpha/ullama.apk}" "$APK_DIR/classes.dex" <<'PY'
import sys, zipfile
with zipfile.ZipFile(sys.argv[1]) as z:
    with open(sys.argv[2], "wb") as f:
        f.write(z.read("classes.dex"))
PY
    DEX_PATH="$APK_DIR/classes.dex"
fi

CC_aarch64_linux_android=aarch64-linux-android24-clang \
CXX_aarch64_linux_android=aarch64-linux-android24-clang++ \
AR_aarch64_linux_android=llvm-ar \
RANLIB_aarch64_linux_android=llvm-ranlib \
CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=aarch64-linux-android24-clang \
RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384" \
    cargo build --release --target aarch64-linux-android --lib

cp "target/aarch64-linux-android/release/libullama.so" "$APK_DIR/lib/arm64-v8a/libullama.so"
"$NDK_BIN/llvm-strip" --strip-unneeded "$APK_DIR/lib/arm64-v8a/libullama.so"

ULLAMA_VERSION_CODE="$VERSION_CODE" \
ULLAMA_VERSION_NAME="$VERSION_NAME" \
ULLAMA_DEBUGGABLE=false \
    python3 scripts/gen-manifest.py "$APK_DIR/AndroidManifest.xml"

"$BUILD_TOOLS/aapt2" compile --dir res -o "$APK_DIR/res.zip"
"$BUILD_TOOLS/aapt2" link -o "$UNSIGNED_APK" \
    --manifest "$APK_DIR/AndroidManifest.xml" \
    -I "$ANDROID_JAR" \
    "$APK_DIR/res.zip"

python3 scripts/package-apk.py \
    "$UNSIGNED_APK" \
    "$DEX_PATH" \
    "$APK_DIR/lib/arm64-v8a/libullama.so"

"$BUILD_TOOLS/zipalign" -f -p 4 "$UNSIGNED_APK" "$ALIGNED_APK"

export ANDROID_KEYSTORE_PASSWORD ANDROID_KEY_PASSWORD
"$BUILD_TOOLS/apksigner" sign \
    --ks "$KEYSTORE" \
    --ks-key-alias "$KEY_ALIAS" \
    --ks-pass "env:ANDROID_KEYSTORE_PASSWORD" \
    --key-pass "env:ANDROID_KEY_PASSWORD" \
    --out "$OUT_APK" \
    "$ALIGNED_APK"

echo "Signed release APK ready: $OUT_APK (versionName=$VERSION_NAME, versionCode=$VERSION_CODE)"

if [[ "${1:-}" == "--install" ]]; then
    ADB_TARGET="${ADB_TARGET:-Pixel-7-Pro.fritz.box:39937}"
    adb -s "$ADB_TARGET" install -r "$OUT_APK"
    adb -s "$ADB_TARGET" shell am start -n io.github.matthias_fauconneau.ullama/.UllamaActivity
fi
