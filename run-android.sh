#!/usr/bin/env bash
set -euo pipefail

# Build, inject classes.dex + UllamaDocumentsProvider manifest entry, align,
# sign, and optionally install/launch Ullama on Android.
#
# Usage:
#   ./run-android.sh                # Build, install, and launch
#   ./run-android.sh --build-only   # Build signed APK only (no adb needed)
#   ./run-android.sh --no-launch    # Build and install, do not launch

build_only=false
launch_app=true
for arg in "$@"; do
    case "$arg" in
        --build-only)
            build_only=true
            ;;
        --no-launch)
            launch_app=false
            ;;
        --help|-h)
            sed -n '4,10p' "$0" | sed 's/^# \{0,1\}//'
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
CLASSES_DIR="target/java-classes"
DEX_DIR="target/java-dex"
APK="target/debug/apk/ullama.apk"
ALIGNED_APK="target/debug/apk/ullama-aligned.apk"
MANIFEST_SRC="target/debug/apk/AndroidManifest.xml"
PATCHED_MANIFEST="target/debug/apk/AndroidManifest-patched.xml"
MANIFEST_APK="target/debug/apk/manifest-only.apk"
STRIPPED_SO="target/debug/apk/libullama-stripped.so"
KEYSTORE="${HOME}/.android/debug.keystore"

mkdir -p "$CLASSES_DIR" "$DEX_DIR"
rm -rf "$CLASSES_DIR"/* "$DEX_DIR"/*

javac --release 8 -cp "$ANDROID_JAR" -d "$CLASSES_DIR" \
    java/io/github/matthias_fauconneau/ullama/UllamaActivity.java \
    java/io/github/matthias_fauconneau/ullama/UllamaDocumentsProvider.java

"$BUILD_TOOLS/d8" --lib "$ANDROID_JAR" --output "$DEX_DIR" \
    $(find "$CLASSES_DIR" -name '*.class')

RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-C link-arg=-Wl,-z,max-page-size=16384" \
cargo apk build --target aarch64-linux-android

python3 - "$MANIFEST_SRC" "$PATCHED_MANIFEST" <<'PY'
import sys
src_path, dst_path = sys.argv[1], sys.argv[2]
with open(src_path, "r", encoding="utf-8") as handle:
    manifest = handle.read()
provider_xml = (
    '<provider '
    'android:name="io.github.matthias_fauconneau.ullama.UllamaDocumentsProvider" '
    'android:authorities="io.github.matthias_fauconneau.ullama.documents" '
    'android:grantUriPermissions="true" '
    'android:exported="true" '
    'android:permission="android.permission.MANAGE_DOCUMENTS">'
    '<intent-filter>'
    '<action android:name="android.content.action.DOCUMENTS_PROVIDER"/>'
    '</intent-filter>'
    '</provider>'
)
if "UllamaDocumentsProvider" not in manifest:
    target = "</application>"
    if target not in manifest:
        raise RuntimeError("Missing </application> in AndroidManifest.xml")
    manifest = manifest.replace(target, provider_xml + target, 1)
with open(dst_path, "w", encoding="utf-8") as handle:
    handle.write(manifest)
PY

rm -f "$MANIFEST_APK" "$STRIPPED_SO"
"$BUILD_TOOLS/aapt2" link -I "$ANDROID_JAR" --manifest "$PATCHED_MANIFEST" -o "$MANIFEST_APK"

cp "target/aarch64-linux-android/debug/libullama.so" "$STRIPPED_SO"
"$NDK_BIN/llvm-strip" --strip-unneeded "$STRIPPED_SO"

python3 - "$APK" "$DEX_DIR/classes.dex" "$MANIFEST_APK" "$STRIPPED_SO" <<'PY'
import os, sys, zipfile
apk_path, dex_path, manifest_apk_path, stripped_so_path = sys.argv[1:5]
with open(dex_path, "rb") as handle:
    dex_bytes = handle.read()
with zipfile.ZipFile(manifest_apk_path, "r") as mzin:
    manifest_bytes = mzin.read("AndroidManifest.xml")
with open(stripped_so_path, "rb") as handle:
    so_bytes = handle.read()
tmp = apk_path + ".tmp"
with zipfile.ZipFile(apk_path, "r") as zin, zipfile.ZipFile(tmp, "w") as zout:
    for item in zin.infolist():
        if (
            item.filename in ("classes.dex", "AndroidManifest.xml", "lib/arm64-v8a/libullama.so")
            or item.filename.startswith("META-INF/")
        ):
            continue
        zout.writestr(item, zin.read(item.filename))
    zout.writestr("AndroidManifest.xml", manifest_bytes, compress_type=zipfile.ZIP_DEFLATED)
    zout.writestr("classes.dex", dex_bytes, compress_type=zipfile.ZIP_DEFLATED)
    zout.writestr("lib/arm64-v8a/libullama.so", so_bytes, compress_type=zipfile.ZIP_DEFLATED)
os.replace(tmp, apk_path)
PY
rm -f "$STRIPPED_SO"

rm -f "$ALIGNED_APK"
"$BUILD_TOOLS/zipalign" -f -p 4 "$APK" "$ALIGNED_APK"
mv "$ALIGNED_APK" "$APK"

"$BUILD_TOOLS/apksigner" sign \
    --ks "$KEYSTORE" \
    --ks-pass pass:android \
    --key-pass pass:android \
    "$APK"

echo "Built signed APK: $APK"

if [[ "$build_only" == true ]]; then
    exit 0
fi

adb install -r "$APK"
if [[ "$launch_app" == true ]]; then
    adb shell am start -n io.github.matthias_fauconneau.ullama/.UllamaActivity
fi
