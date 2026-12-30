#!/usr/bin/env bash
set -euo pipefail

PHONE_HOST="${PHONE_HOST:-Pixel-7-Pro.fritz.box}"
SSH_USER="${SSH_USER:-u0_a602}"
SSH_PORT="${SSH_PORT:-8022}"

usage() {
    cat <<'EOF'
Usage:
  scripts/connect-phone.sh pair <pairing-port> <6-digit-code>
  scripts/connect-phone.sh connect <adb-port>
  scripts/connect-phone.sh status
EOF
}

command="${1:-status}"
case "$command" in
    pair)
        pairing_port="${2:?missing pairing-port}"
        pairing_code="${3:?missing 6-digit-code}"
        adb pair "${PHONE_HOST}:${pairing_port}" "$pairing_code"
        ;;
    connect)
        adb_port="${2:?missing adb-port}"
        adb connect "${PHONE_HOST}:${adb_port}"
        adb devices -l
        ;;
    status)
        echo "=== ADB devices ==="
        adb devices -l
        echo "=== Termux SSH ==="
        ssh -o BatchMode=yes -o ConnectTimeout=5 -p "$SSH_PORT" "${SSH_USER}@${PHONE_HOST}" \
            "echo SSH_OK user=\$(whoami) host=\$(hostname)" 2>&1 || true
        ;;
    *)
        usage
        exit 1
        ;;
esac
