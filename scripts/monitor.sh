#!/usr/bin/env bash
set -euo pipefail

PACKAGE="io.github.matthias_fauconneau.ullama"
PHONE_HOST="${PHONE_HOST:-Pixel-7-Pro.fritz.box}"
SSH_USER="${SSH_USER:-u0_a602}"
SSH_PORT="${SSH_PORT:-8022}"
ADB_TARGET="${ADB_TARGET:-}"
SCREENSHOT_PATH=""
SKIP_SSH=0

while [ "$#" -gt 0 ]; do
    case "$1" in
        --screenshot)
            SCREENSHOT_PATH="${2:?missing screenshot output path}"
            shift 2
            ;;
        --no-ssh)
            SKIP_SSH=1
            shift
            ;;
        --target)
            ADB_TARGET="${2:?missing adb target}"
            shift 2
            ;;
        -h|--help)
            cat <<'EOF'
Usage: scripts/monitor.sh [--target <serial>] [--screenshot <path.png>] [--no-ssh]

Checks ullama health via ADB (pidof, CPU/RAM, recent logs) and Termux/OpenCode
status via passwordless SSH (active build/agent processes, git status, boot log).
EOF
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            exit 1
            ;;
    esac
done

adb_command=(adb)
if [ -n "$ADB_TARGET" ]; then
    adb_command+=(-s "$ADB_TARGET")
fi

echo "=== ADB devices ==="
adb devices -l

echo "=== ullama process ==="
app_pid="$("${adb_command[@]}" shell pidof "$PACKAGE" 2>/dev/null | tr -d '\r' || true)"
if [ -n "$app_pid" ]; then
    echo "PID: $app_pid"
    "${adb_command[@]}" shell top -b -n 1 -p "$app_pid" 2>/dev/null | tail -n 5 || true
else
    echo "NOT RUNNING"
fi

echo "=== Recent ullama / crash logs ==="
"${adb_command[@]}" logcat -d -t 150 2>/dev/null \
    | grep -i -E "ullama|UllamaActivity|RustPanic|AndroidRuntime|cranelift_jit" \
    | tail -n 25 || true

if [ -n "$SCREENSHOT_PATH" ]; then
    "${adb_command[@]}" exec-out screencap -p > "$SCREENSHOT_PATH"
    echo "Saved screenshot: $SCREENSHOT_PATH"
fi

if [ "$SKIP_SSH" -eq 0 ]; then
    echo "=== Termux / OpenCode (SSH) ==="
    if ssh -o BatchMode=yes -o ConnectTimeout=5 -p "$SSH_PORT" "${SSH_USER}@${PHONE_HOST}" \
        "echo '--- active processes ---'
         ps -ef | grep -i -E 'opencode|cargo|rustc|apksigner|rebuild\.sh|ullama' | grep -v grep || true
         echo '--- ~/ullama ---'
         git -C ~/ullama status -sb 2>&1 || true
         echo '--- ~/ui ---'
         git -C ~/ui status -sb 2>&1 || true
         echo '--- opencode-boot.log (tail) ---'
         tail -n 10 /data/data/com.termux/files/usr/var/log/opencode-boot.log 2>&1 || true"
    then
        :
    else
        echo "SSH unreachable at ${SSH_USER}@${PHONE_HOST}:${SSH_PORT}"
    fi
fi
