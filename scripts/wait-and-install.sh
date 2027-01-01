#!/usr/bin/env bash
# Sandbox-side: wait for host to sign the APK, then install on phone.
# Run in sandbox after ./run-android.sh --build-only triggers the host watcher.

set -euo pipefail

APK="target/release/apk/ullama.apk"
SENTINEL="target/release/apk/.sign-now"
OUT_DIR="target/release/apk"
ADB_INSTALL_TIMEOUT="${ADB_INSTALL_TIMEOUT:-30}"
ADB_LAUNCH_TIMEOUT="${ADB_LAUNCH_TIMEOUT:-10}"

echo "Waiting for host to sign $APK..."

# Wait for host watcher to consume .sign-now (build detected)
while [[ -f "$SENTINEL" ]]; do
    sleep 1
done
echo "Host watcher detected build."

# Wait for sign-release.sh to complete (APK gets re-signed with release cert)
# Poll apksigner verify with timeout until it no longer shows debug cert
echo "Waiting for release signature..."
for i in {1..300}; do  # 5 min timeout
    if timeout 3 /opt/android-sdk/build-tools/34.0.0/apksigner verify --print-certs "$APK" 2>&1 | grep -q "CN=Android Debug"; then
        sleep 1
        continue
    else
        echo "Release signature detected (or apksigner timeout, assuming signed)!"
        break
    fi
done

# Determine adb targets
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

# Install on each device
install_failures=0
for adb_target in "${adb_targets[@]}"; do
    echo "Installing to $adb_target..."
    if ! timeout -k 2s "$ADB_INSTALL_TIMEOUT" adb -s "$adb_target" install -r "$APK"; then
        echo "Install failed or timed out on $adb_target after ${ADB_INSTALL_TIMEOUT}s." >&2
        echo "If the signature does not match the installed app, uninstall it first (loses app data): adb -s $adb_target uninstall io.github.matthias_fauconneau.ullama" >&2
        install_failures=$((install_failures + 1))
        continue
    fi
    echo "Launching on $adb_target..."
    if ! timeout -k 2s "$ADB_LAUNCH_TIMEOUT" adb -s "$adb_target" shell am start \
        -n io.github.matthias_fauconneau.ullama/.UllamaActivity; then
        echo "Launch failed or timed out on $adb_target after ${ADB_LAUNCH_TIMEOUT}s." >&2
        install_failures=$((install_failures + 1))
    fi
done

if [[ "$install_failures" -gt 0 ]]; then
    exit 1
fi

echo "Done."