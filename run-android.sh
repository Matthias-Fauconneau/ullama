#!/usr/bin/env bash
set -euo pipefail

export ANDROID_HOME="${ANDROID_HOME:-/opt/android-sdk}"
export ANDROID_NDK_ROOT="${ANDROID_NDK_ROOT:-$ANDROID_HOME/ndk/27.2.12479018}"
BUILD_TOOLS="$ANDROID_HOME/build-tools/34.0.0"
ANDROID_JAR="$ANDROID_HOME/platforms/android-34/android.jar"
CLASSES_DIR="target/java-classes"
DEX_DIR="target/java-dex"
APK="target/debug/apk/ullama.apk"
ALIGNED_APK="target/debug/apk/ullama-aligned.apk"
KEYSTORE="${HOME}/.android/debug.keystore"

mkdir -p "$CLASSES_DIR" "$DEX_DIR"
rm -rf "$CLASSES_DIR"/* "$DEX_DIR"/*

javac --release 8 -cp "$ANDROID_JAR" -d "$CLASSES_DIR" \
    java/io/github/matthias_fauconneau/ullama/UllamaActivity.java

"$BUILD_TOOLS/d8" --lib "$ANDROID_JAR" --output "$DEX_DIR" \
    $(find "$CLASSES_DIR" -name '*.class')

cargo apk build --target aarch64-linux-android

python3 - "$APK" "$DEX_DIR/classes.dex" <<'PY'
import sys, zipfile
apk_path, dex_path = sys.argv[1], sys.argv[2]
with open(dex_path, "rb") as f:
    dex_bytes = f.read()
tmp = apk_path + ".tmp"
with zipfile.ZipFile(apk_path, "r") as zin, zipfile.ZipFile(tmp, "w") as zout:
    for item in zin.infolist():
        if item.filename == "classes.dex" or item.filename.startswith("META-INF/"):
            continue
        zout.writestr(item, zin.read(item.filename))
    zout.writestr("classes.dex", dex_bytes, compress_type=zipfile.ZIP_DEFLATED)
import os
os.replace(tmp, apk_path)
PY

rm -f "$ALIGNED_APK"
"$BUILD_TOOLS/zipalign" -f -p 4 "$APK" "$ALIGNED_APK"
mv "$ALIGNED_APK" "$APK"

"$BUILD_TOOLS/apksigner" sign \
    --ks "$KEYSTORE" \
    --ks-pass pass:android \
    --key-pass pass:android \
    "$APK"

adb install -r "$APK"
adb shell am start -n io.github.matthias_fauconneau.ullama/.UllamaActivity
