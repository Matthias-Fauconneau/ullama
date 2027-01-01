#!/usr/bin/env bash
# Host-side release signing for Ullama.
# Run on your HOST (not in sandbox) after ./run-android.sh --build-only
#
# Reads secrets from ~/.config/ullama/signing.env (not tracked):
#   ANDROID_KEYSTORE_PASSWORD=...
#   ANDROID_KEY_PASSWORD=...
#   ANDROID_KEYSTORE_PATH=~/ullama-release.jks  (optional)
#   ANDROID_KEY_ALIAS=ullama                    (optional)

set -euo pipefail

APK="${1:-target/release/apk/ullama.apk}"
SIGNING_ENV="${HOME}/.config/ullama/signing.env"

if [[ ! -f "$SIGNING_ENV" ]]; then
    echo "Signing config not found: $SIGNING_ENV" >&2
    echo "Create it with ANDROID_KEYSTORE_PASSWORD and ANDROID_KEY_PASSWORD" >&2
    exit 1
fi

set -a
# shellcheck source=/dev/null
source "$SIGNING_ENV"
set +a

: "${ANDROID_KEYSTORE_PASSWORD:?ANDROID_KEYSTORE_PASSWORD must be set in $SIGNING_ENV}"
: "${ANDROID_KEY_PASSWORD:?ANDROID_KEY_PASSWORD must be set in $SIGNING_ENV}"

KEYSTORE="${ANDROID_KEYSTORE_PATH:-$HOME/ullama-release.jks}"
ALIAS="${ANDROID_KEY_ALIAS:-ullama}"

if [[ ! -f "$KEYSTORE" ]]; then
    echo "Keystore not found: $KEYSTORE" >&2
    exit 1
fi

if [[ ! -f "$APK" ]]; then
    echo "APK not found: $APK" >&2
    echo "Run ./run-android.sh --build-only first" >&2
    exit 1
fi

echo "Signing $APK with $KEYSTORE (alias: $ALIAS)..."

# Ensure Android SDK build-tools in PATH (adjust if your SDK is elsewhere)
export PATH="${ANDROID_HOME:-$HOME/Android/Sdk}/build-tools/34.0.0:$PATH"

apksigner sign \
    --ks "$KEYSTORE" \
    --ks-key-alias "$ALIAS" \
    --ks-pass "env:ANDROID_KEYSTORE_PASSWORD" \
    --key-pass "env:ANDROID_KEY_PASSWORD" \
    --out "$APK" \
    "$APK"

echo "Signed: $APK"
apksigner verify --print-certs "$APK"