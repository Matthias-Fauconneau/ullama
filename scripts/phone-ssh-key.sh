#!/usr/bin/env bash
set -euo pipefail

# Print the phone's Termux SSH public key so it can be installed on the Oracle
# relay worker with:
#   ./oracle/setup.sh --phone-ssh-key "<KEY>" ...
#
# `adb shell` runs as Android's `shell` user and cannot read Termux's app-private
# data (/data/data/com.termux/files/...) on a non-rooted phone, so adb alone
# cannot pull the key. Since you run sshd on the phone (see AGENTS.md), use SSH:
#
#   ssh -p <wireless-adb-port> u0_a602@<phone-host> cat ~/.ssh/id_ed25519.pub
#
# Examples:
#   ./scripts/phone-ssh-key.sh                          # tries SSH from env vars
#   PHONE_HOST=Pixel-7-Pro.fritz.box PHONE_SSH_PORT=39937 ./scripts/phone-ssh-key.sh
#
# If sshd isn't reachable, copy the key manually from the phone terminal:
#   # in Termux: cat ~/.ssh/id_ed25519.pub   (then copy-paste to your host)
#
# Usage:
#   ADB_TARGET=<serial> ./scripts/phone-ssh-key.sh [KEY_PATH_ON_PHONE]
#
# If KEY_PATH_ON_PHONE is given it is catted directly via adb shell (useful if
# you've placed the key somewhere both shell and Termux can reach).

KEY_PATH_ON_PHONE="${1:-}"
ADB_TARGET="${ADB_TARGET:-}"
# Defaults from AGENTS.md: Pixel 7 Pro runs Termux sshd on 8022 as u0_a602.
PHONE_HOST="${PHONE_HOST:-Pixel-7-Pro.fritz.box}"
PHONE_SSH_PORT="${PHONE_SSH_PORT:-8022}"
SSH_USER="${SSH_USER:-u0_a602}"

adb_command=(adb)
if [ -n "$ADB_TARGET" ]; then
    adb_command+=(-s "$ADB_TARGET")
fi

if [ -n "$KEY_PATH_ON_PHONE" ]; then
    "${adb_command[@]}" shell "cat '$KEY_PATH_ON_PHONE' 2>/dev/null || true"
    exit 0
fi

# Cross the device boundary: ssh to the phone's Termux sshd and cat the key.
pubkey="$(ssh -p "$PHONE_SSH_PORT" -o BatchMode=yes -o StrictHostKeyChecking=accept-new \
    "${SSH_USER}@${PHONE_HOST}" "cat ~/.ssh/id_ed25519.pub 2>/dev/null || cat ~/.ssh/id_rsa.pub 2>/dev/null || true")"
if [ -n "$pubkey" ]; then
    echo "$pubkey"
    exit 0
fi

# Best-effort adb fallbacks (only works for paths readable by the shell user).
for key in ~/.ssh/id_ed25519.pub ~/.ssh/id_rsa.pub ~/.ssh/id_ecdsa.pub; do
    pubkey="$("${adb_command[@]}" shell "cat '$key' 2>/dev/null || true")"
    if [ -n "$pubkey" ]; then
        echo "$pubkey"
        exit 0
    fi
done

echo "Could not read the phone's SSH public key." >&2
echo "" >&2
echo "Termux app data isn't accessible to adb shell on a non-rooted phone." >&2
echo "Use sshd on the phone instead (see AGENTS.md):" >&2
echo "" >&2
echo "  # create a key in Termux if needed:" >&2
echo "  ssh-keygen -t ed25519 -f ~/.ssh/id_ed25519 -N ''" >&2
echo "" >&2
echo "  # pull it to your host over ssh:" >&2
echo "  PHONE_HOST=Pixel-7-Pro.fritz.box PHONE_SSH_PORT=39937 ./scripts/phone-ssh-key.sh" >&2
echo "" >&2
echo "  # or copy to a file:" >&2
echo "  scp -P 39937 u0_a602@Pixel-7-Pro.fritz.box:~/.ssh/id_ed25519.pub ./phone_key.pub" >&2
echo "" >&2
echo "  # then paste the key into setup.sh:" >&2
echo "  ./oracle/setup.sh --phone-ssh-key \"ssh-ed25519 AAAA...\" ..." >&2
exit 1
