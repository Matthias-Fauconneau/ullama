#!/usr/bin/env bash
set -euo pipefail

PUBKEY_PATH="${1:-$HOME/.ssh/id_ed25519.pub}"
ADB_TARGET="${ADB_TARGET:-}"

if [ ! -f "$PUBKEY_PATH" ]; then
    echo "Public key not found: $PUBKEY_PATH" >&2
    exit 1
fi

pubkey="$(tr -d '\r\n' < "$PUBKEY_PATH")"
adb_command=(adb)
if [ -n "$ADB_TARGET" ]; then
    adb_command+=(-s "$ADB_TARGET")
fi

"${adb_command[@]}" shell "printf '%s\n' \
    '#!/bin/sh' \
    'mkdir -p ~/.ssh && chmod 700 ~/.ssh' \
    'echo \"${pubkey}\" >> ~/.ssh/authorized_keys' \
    'chmod 600 ~/.ssh/authorized_keys' \
    'whoami' \
    'echo DONE' > /sdcard/k.sh"

echo "Pushed /sdcard/k.sh with key from $PUBKEY_PATH"
echo "Run this in Termux:"
echo "  sh /sdcard/k.sh"
echo "After verifying passwordless SSH, clean up with:"
echo "  adb shell rm -f /sdcard/k.sh"
