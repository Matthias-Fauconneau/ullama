#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

RELAY_HOST="${RELAY_HOST:-140.86.213.90}"
RELAY_USER="${RELAY_USER:-ubuntu}"
SSH_KEY="${SSH_KEY:-$HOME/Downloads/ssh-key-2026-12-31.key}"
REMOTE_DIR="${REMOTE_DIR:-/var/lib/ullama-relay/examples}"

find_examples_dir() {
    if [[ -n "${ULAM_EXAMPLES_DIR:-}" && -d "${ULAM_EXAMPLES_DIR}" ]]; then
        echo "${ULAM_EXAMPLES_DIR}"
        return
    fi
    if [[ -d "${REPO_ROOT}/../iso-hex-renderer/ulam/examples" ]]; then
        echo "${REPO_ROOT}/../iso-hex-renderer/ulam/examples"
        return
    fi
    local cargo_home="${CARGO_HOME:-$HOME/.cargo}"
    local newest=""
    local newest_mtime=0
    for candidate in "${cargo_home}"/git/checkouts/ulam-*/*/examples; do
        [[ -d "${candidate}" ]] || continue
        local mtime
        mtime="$(stat -c %Y "${candidate}" 2>/dev/null || echo 0)"
        if (( mtime >= newest_mtime )); then
            newest_mtime="${mtime}"
            newest="${candidate}"
        fi
    done
    if [[ -n "${newest}" ]]; then
        echo "${newest}"
        return
    fi
    echo "Could not locate ulam examples directory" >&2
    exit 1
}

EXAMPLES_DIR="$(find_examples_dir)"
STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "${STAGE_DIR}"' EXIT

echo "Staging examples from: ${EXAMPLES_DIR}"
cp -p "${EXAMPLES_DIR}"/*.ulam "${STAGE_DIR}/"

# Overlay tracked src/examples/*.ulam only when newer than the checkout copy.
for local_file in "${REPO_ROOT}"/src/examples/*.ulam; do
    [[ -f "${local_file}" ]] || continue
    name="$(basename "${local_file}")"
    if [[ ! -f "${STAGE_DIR}/${name}" || "${local_file}" -nt "${STAGE_DIR}/${name}" ]]; then
        echo "Overlaying newer local file: ${name}"
        cp -p "${local_file}" "${STAGE_DIR}/${name}"
    fi
done

count="$(ls -1 "${STAGE_DIR}"/*.ulam | wc -l)"
echo "Uploading ${count} .ulam examples to ${RELAY_USER}@${RELAY_HOST}:${REMOTE_DIR} ..."

ssh -i "${SSH_KEY}" -o StrictHostKeyChecking=accept-new "${RELAY_USER}@${RELAY_HOST}" \
    "sudo mkdir -p '${REMOTE_DIR}' && sudo chown ${RELAY_USER}:${RELAY_USER} '${REMOTE_DIR}'"

rsync -av --delete --times --chmod=D755,F644 --include='*.ulam' --exclude='*' \
    -e "ssh -i ${SSH_KEY} -o StrictHostKeyChecking=accept-new" \
    "${STAGE_DIR}/" "${RELAY_USER}@${RELAY_HOST}:${REMOTE_DIR}/"

echo "Done. Verifying manifest..."
curl -sS "https://${RELAY_HOST}.sslip.io/v1/examples" | python3 -c "
import json, sys
data = json.load(sys.stdin)
print(f\"version={data['version'][:12]}... count={len(data['examples'])}\")
"
