#!/usr/bin/env bash
# Host-side auto-sign watcher for Ullama.
# Run on your HOST (not in sandbox) in a dedicated terminal:
#   ./scripts/watch-and-sign.sh
#
# Watches for .sign-now sentinel written by run-android.sh --build-only,
# shows a notification, waits for user confirmation (left-click on mako / zenity),
# then triggers sign-release.sh.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(dirname "$SCRIPT_DIR")"
APK_DIR="$ROOT_DIR/target/release/apk"
SENTINEL="$APK_DIR/.sign-now"
SIGN_SCRIPT="$SCRIPT_DIR/sign-release.sh"

if [[ ! -f "$SIGN_SCRIPT" ]]; then
    echo "sign-release.sh not found at $SIGN_SCRIPT" >&2
    exit 1
fi

# Send notification and wait for user confirmation.
# Tries: zenity (GTK), kdialog (KDE), then notify-send + stdin fallback.
confirm_sign() {
    local msg="$1"
    if command -v zenity >/dev/null 2>&1; then
        zenity --question --title="Ullama Build Ready" --text="$msg" --ok-label="Sign" --cancel-label="Skip" 2>/dev/null
        return $?
    elif command -v kdialog >/dev/null 2>&1; then
        kdialog --title "Ullama Build Ready" --yesno "$msg" --yes-label "Sign" --no-label "Skip" 2>/dev/null
        return $?
    elif command -v notify-send >/dev/null 2>&1; then
        # notify-send with mako: use -A for action button + -w to wait for click
        # Action format: "name=Label" - prints "name" to stdout when clicked
        if notify-send -u normal -a "Ullama" -w -A "sign=Sign" -A "skip=Skip" "Build Ready" "$msg"; then
            # Clicked "Sign" -> returns 0, prints "sign"
            return 0
        else
            # Clicked "Skip" or timeout -> returns non-zero
            return 1
        fi
    else
        echo "$msg" >&2
        read -r -p "Sign now? [y/N] " -n 1 -t 300 || return 1
        echo
        [[ $REPLY =~ ^[Yy]$ ]]
    fi
}

echo "Watching $SENTINEL for build completion..."
echo "Run './run-android.sh --build-only' in sandbox to trigger."

while true; do
    if [[ -f "$SENTINEL" ]]; then
        rm -f "$SENTINEL"
        echo "=== Build sentinel detected at $(date) ==="
        
        APK_PATH="$APK_DIR/ullama.apk"
        if confirm_sign "APK built: $APK_PATH\nSign with release keystore?"; then
            if "$SIGN_SCRIPT"; then
                echo "=== Signed successfully at $(date) ==="
                notify-send -u low -a "Ullama" "Sign Complete" "$APK_PATH signed" 2>/dev/null || true
            else
                echo "=== Sign failed at $(date) ===" >&2
                notify-send -u critical -a "Ullama" "Sign Failed" "Check terminal for details" 2>/dev/null || true
            fi
        else
            echo "=== Sign skipped by user at $(date) ==="
            notify-send -u low -a "Ullama" "Sign Skipped" "APK left debug-signed" 2>/dev/null || true
        fi
        echo "Watching for next build..."
    fi
    sleep 1
done