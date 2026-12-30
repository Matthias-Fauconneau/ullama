#!/usr/bin/env bash
set -euo pipefail

PACKAGE="io.github.matthias_fauconneau.ullama"
ACTIVITY="$PACKAGE/.UllamaActivity"
WAYDROID_ADB="${WAYDROID_ADB:-192.168.240.112:5555}"
ANDROID_HOME="${ANDROID_HOME:-/opt/android-sdk}"
ANDROID_NDK_ROOT="${ANDROID_NDK_ROOT:-$ANDROID_HOME/ndk/27.2.12479018}"
BUILD_TOOLS="$ANDROID_HOME/build-tools/34.0.0"
LLVM_STRIP="$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-strip"
KEYSTORE="${HOME}/.android/debug.keystore"
SOURCE_APK="target/debug/apk/ullama.apk"
SOURCE_SO="target/aarch64-linux-android/debug/libullama.so"
STRIPPED_SO="/tmp/libullama-stripped.so"
WAYDROID_APK="/tmp/ullama-waydroid.apk"
ALIGNED_APK="/tmp/ullama-waydroid-aligned.apk"
TIMEOUT_SECONDS="${TIMEOUT_SECONDS:-25}"
SCREENSHOT_PATH=""
SKIP_INSTALL=0

while [ "$#" -gt 0 ]; do
    case "$1" in
        --screenshot)
            SCREENSHOT_PATH="${2:?missing screenshot output path}"
            shift 2
            ;;
        --skip-install)
            SKIP_INSTALL=1
            shift
            ;;
        --target)
            WAYDROID_ADB="${2:?missing adb target}"
            shift 2
            ;;
        -h|--help)
            cat <<'EOF'
Usage: scripts/test-waydroid.sh [--target <ip:port>] [--skip-install] [--screenshot <path.png>]

Strips libullama.so into a compact APK (/tmp/ullama-waydroid.apk), installs it on
Waydroid, launches UllamaActivity, and asserts that the process stays alive,
JIT-compiles dna.ulam, and emits no RustPanic/FATAL EXCEPTION logs.
EOF
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            exit 1
            ;;
    esac
done

status_output="$(waydroid status)"
echo "$status_output"
if ! echo "$status_output" | grep -q "Container:.*RUNNING"; then
    echo "ERROR: Waydroid container is not RUNNING. Start it with 'waydroid show-full-ui'." >&2
    exit 1
fi

adb connect "$WAYDROID_ADB" >/dev/null
# Match Pixel 7 Pro physical dimensions and density for realistic testing.
adb -s "$WAYDROID_ADB" shell wm size 1440x3120 >/dev/null
adb -s "$WAYDROID_ADB" shell wm density 560 >/dev/null

if [ "$SKIP_INSTALL" -eq 0 ]; then
    if [ ! -f "$SOURCE_APK" ] || [ ! -f "$SOURCE_SO" ]; then
        echo "ERROR: Build artifacts missing ($SOURCE_APK or $SOURCE_SO)." >&2
        exit 1
    fi

    echo "=== Stripping and repackaging APK ==="
    cp "$SOURCE_SO" "$STRIPPED_SO"
    "$LLVM_STRIP" --strip-unneeded "$STRIPPED_SO"

    python3 - "$SOURCE_APK" "$WAYDROID_APK" "$STRIPPED_SO" <<'PY'
import sys, zipfile
source_apk, destination_apk, stripped_so_path = sys.argv[1], sys.argv[2], sys.argv[3]
with open(stripped_so_path, "rb") as file:
    so_bytes = file.read()
with zipfile.ZipFile(source_apk, "r") as zin, zipfile.ZipFile(destination_apk, "w") as zout:
    for item in zin.infolist():
        if item.filename.startswith("META-INF/"):
            continue
        if item.filename == "lib/arm64-v8a/libullama.so":
            zout.writestr(item.filename, so_bytes, compress_type=zipfile.ZIP_STORED)
        else:
            zout.writestr(item, zin.read(item.filename))
PY
    rm -f "$STRIPPED_SO" "$ALIGNED_APK"
    "$BUILD_TOOLS/zipalign" -f -p 4 "$WAYDROID_APK" "$ALIGNED_APK"
    mv "$ALIGNED_APK" "$WAYDROID_APK"
    "$BUILD_TOOLS/apksigner" sign \
        --ks "$KEYSTORE" \
        --ks-pass pass:android \
        --key-pass pass:android \
        "$WAYDROID_APK"

    echo "=== Installing on Waydroid ($WAYDROID_ADB) ==="
    adb -s "$WAYDROID_ADB" install -r "$WAYDROID_APK"
fi

echo "=== Launching $ACTIVITY ==="
adb -s "$WAYDROID_ADB" logcat -c
adb -s "$WAYDROID_ADB" shell am force-stop "$PACKAGE"
adb -s "$WAYDROID_ADB" shell am start -n "$ACTIVITY"

deadline=$((SECONDS + TIMEOUT_SECONDS))
jit_ready=0
app_pid=""

while [ "$SECONDS" -lt "$deadline" ]; do
    app_pid="$(adb -s "$WAYDROID_ADB" shell pidof "$PACKAGE" 2>/dev/null | tr -d '\r' || true)"
    logs="$(adb -s "$WAYDROID_ADB" logcat -d 2>/dev/null || true)"

    if echo "$logs" | grep -q -E "RustPanic|FATAL EXCEPTION|SIGSEGV|SIGABRT"; then
        echo "FAIL: Crash detected in logcat:" >&2
        echo "$logs" | grep -E "RustPanic|FATAL EXCEPTION|SIGSEGV|SIGABRT|ullama" | tail -n 30 >&2
        exit 1
    fi

    if [ -n "$app_pid" ] && echo "$logs" | grep -q "JIT compiled .*dna\.ulam"; then
        jit_ready=1
        break
    fi

    sleep 1
done

if [ -n "$SCREENSHOT_PATH" ]; then
    adb -s "$WAYDROID_ADB" exec-out screencap -p > "$SCREENSHOT_PATH"
    echo "Saved screenshot: $SCREENSHOT_PATH"
fi

if [ -z "$app_pid" ]; then
    echo "FAIL: $PACKAGE is not running after ${TIMEOUT_SECONDS}s" >&2
    exit 1
fi

if [ "$jit_ready" -eq 0 ]; then
    echo "FAIL: Did not observe 'JIT compiled ... dna.ulam' within ${TIMEOUT_SECONDS}s" >&2
    adb -s "$WAYDROID_ADB" logcat -d | grep -i "ullama" | tail -n 20 >&2
    exit 1
fi

echo "PASS: $PACKAGE running (PID $app_pid), dna.ulam JIT compiled, no crashes."
