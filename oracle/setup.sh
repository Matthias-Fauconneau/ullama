#!/usr/bin/env bash
set -euo pipefail

# Bootstrap an Oracle Cloud Always Free Ubuntu VM as a minimal, leak-free HTTPS
# relay forwarding Ullama requests to LM Studio over NetBird.
#
# Usage:
#   sudo ./setup.sh --lmstudio-upstream http://100.x.y.z:1234 [options]
#
# Options:
#   --lmstudio-upstream URL        Required. LM Studio base URL over NetBird (e.g. http://100.64.0.10:1234)
#   --lmstudio-api-key KEY         Optional. Server-side Bearer token for LM Studio (never exposed to clients)
#   --lmstudio-model NAME          Optional. Server-side LM Studio model identifier (never exposed to clients)
#   --domain DOMAIN                Optional. Public domain for Caddy HTTPS (defaults to <public-ip>.sslip.io)
#   --netbird-setup-key KEY        Optional. NetBird setup key for non-interactive enrollment
#   --netbird-management-url URL   Optional. Custom NetBird management URL for self-hosted NetBird
#   --phone-ssh-key KEY            Optional. The phone's Termux SSH public key to install into this
#                                  worker's authorized_keys (ubuntu + root) so the phone can SSH in.
#   --phone-ssh-key-file PATH      Optional. Path to a file containing the phone's SSH public key.
#   --help                         Show this help message
#
# Equivalent environment variables:
#   LMSTUDIO_UPSTREAM, LMSTUDIO_API_KEY, LMSTUDIO_MODEL, PUBLIC_DOMAIN, NETBIRD_SETUP_KEY,
#   NETBIRD_MANAGEMENT_URL, PHONE_SSH_KEY, PHONE_SSH_KEY_FILE

script_directory="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
caddy_template_file="${script_directory}/Caddyfile.template"
relay_source_file="${script_directory}/relay.py"
service_template_file="${script_directory}/ullama-relay.service.template"

caddyfile_path="/etc/caddy/Caddyfile"
relay_install_directory="/opt/ullama-relay"
relay_install_path="${relay_install_directory}/relay.py"
relay_env_directory="/etc/ullama-relay"
relay_env_path="${relay_env_directory}/env"
service_unit_path="/etc/systemd/system/ullama-relay.service"

# Load previous values from the existing env file so a key-only (or any partial)
# update preserves settings that aren't repeated on the command line.
if [[ -f "${relay_env_path}" ]]; then
    # shellcheck source=/dev/null
    source "${relay_env_path}"
fi

# Command-line flags and environment variables override the saved file values.
lmstudio_upstream="${LMSTUDIO_UPSTREAM:-${lmstudio_upstream:-}}"
lmstudio_api_key="${LMSTUDIO_API_KEY:-${lmstudio_api_key:-}}"
lmstudio_model="${LMSTUDIO_MODEL:-${lmstudio_model:-}}"
public_domain="${PUBLIC_DOMAIN:-${public_domain:-}}"
netbird_setup_key="${NETBIRD_SETUP_KEY:-${netbird_setup_key:-}}"
netbird_management_url="${NETBIRD_MANAGEMENT_URL:-${netbird_management_url:-}}"
phone_ssh_key="${PHONE_SSH_KEY:-${phone_ssh_key:-}}"
phone_ssh_key_file="${PHONE_SSH_KEY_FILE:-${phone_ssh_key_file:-}}"

print_usage() {
    sed -n '3,25p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --lmstudio-upstream)
            lmstudio_upstream="${2:-}"
            shift 2
            ;;
        --lmstudio-api-key)
            lmstudio_api_key="${2:-}"
            shift 2
            ;;
        --lmstudio-model)
            lmstudio_model="${2:-}"
            shift 2
            ;;
        --domain)
            public_domain="${2:-}"
            shift 2
            ;;
        --netbird-setup-key)
            netbird_setup_key="${2:-}"
            shift 2
            ;;
        --netbird-management-url)
            netbird_management_url="${2:-}"
            shift 2
            ;;
        --phone-ssh-key)
            phone_ssh_key="${2:-}"
            shift 2
            ;;
        --phone-ssh-key-file)
            phone_ssh_key_file="${2:-}"
            shift 2
            ;;
        --help|-h)
            print_usage
            exit 0
            ;;
        *)
            echo "Error: unknown argument '$1'" >&2
            print_usage >&2
            exit 1
            ;;
    esac
done

if [[ "${EUID}" -ne 0 ]]; then
    echo "Error: please run this script as root (for example: sudo ./setup.sh ...)." >&2
    exit 1
fi

if [[ -z "${lmstudio_upstream}" ]]; then
    echo "Error: --lmstudio-upstream (or LMSTUDIO_UPSTREAM) is required." >&2
    print_usage >&2
    exit 1
fi

# Strip any trailing slash so upstream URLs stay clean.
lmstudio_upstream="${lmstudio_upstream%/}"

if [[ ! "${lmstudio_upstream}" =~ ^https?:// ]]; then
    echo "Error: --lmstudio-upstream must start with http:// or https:// (got '${lmstudio_upstream}')." >&2
    exit 1
fi

for required_file in "${caddy_template_file}" "${relay_source_file}" "${service_template_file}"; do
    if [[ ! -f "${required_file}" ]]; then
        echo "Error: missing required file at ${required_file}." >&2
        exit 1
    fi
done

detect_public_ip_address() {
    curl -fsS --max-time 10 https://api.ipify.org \
        || curl -fsS --max-time 10 https://ifconfig.me/ip
}

if [[ -z "${public_domain}" ]]; then
    echo "No --domain provided; detecting public IPv4 address for sslip.io..."
    public_ip_address="$(detect_public_ip_address | tr -d '[:space:]')"
    if [[ -z "${public_ip_address}" ]]; then
        echo "Error: could not detect public IP address. Pass --domain explicitly." >&2
        exit 1
    fi
    public_domain="${public_ip_address}.sslip.io"
fi

echo "==> Target public domain: ${public_domain}"

echo "==> Installing base dependencies..."
export DEBIAN_FRONTEND=noninteractive
apt-get update -y
apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    gnupg \
    debian-keyring \
    debian-archive-keyring \
    apt-transport-https \
    python3

echo "==> Installing NetBird..."
if ! command -v netbird >/dev/null 2>&1; then
    curl -fsSL https://pkgs.netbird.io/install.sh | sh
fi
systemctl enable --now netbird

if [[ -n "${netbird_setup_key}" ]]; then
    echo "==> Connecting this VM to NetBird using the provided setup key..."
    netbird_arguments=(up --setup-key "${netbird_setup_key}")
    if [[ -n "${netbird_management_url}" ]]; then
        netbird_arguments+=(--management-url "${netbird_management_url}")
    fi
    netbird "${netbird_arguments[@]}"
else
    echo "==> Skipping automatic NetBird enrollment (no --netbird-setup-key provided)."
    echo "    After this script finishes, run: sudo netbird up"
fi

echo "==> Installing Caddy..."
if ! command -v caddy >/dev/null 2>&1; then
    curl -fsSL https://dl.cloudsmith.io/public/caddy/stable/gpg.key \
        | gpg --dearmor --yes -o /usr/share/keyrings/caddy-stable-archive-keyring.gpg
    curl -fsSL https://dl.cloudsmith.io/public/caddy/stable/debian.deb.txt \
        | tee /etc/apt/sources.list.d/caddy-stable.list >/dev/null
    apt-get update -y
    apt-get install -y caddy
fi

echo "==> Configuring OS firewall for HTTP (80) and HTTPS (443)..."
if command -v ufw >/dev/null 2>&1 && ufw status | grep -q "Status: active"; then
    ufw allow 80/tcp
    ufw allow 443/tcp
elif command -v iptables >/dev/null 2>&1; then
    # Oracle Cloud Ubuntu images ship with iptables rules that reject non-SSH ingress by default.
    for port in 80 443; do
        if ! iptables -C INPUT -p tcp --dport "${port}" -m conntrack --ctstate NEW,ESTABLISHED -j ACCEPT 2>/dev/null; then
            reject_line="$(iptables -L INPUT --line-numbers -n | awk '/REJECT/ {print $1; exit}')"
            if [[ -n "${reject_line}" ]]; then
                iptables -I INPUT "${reject_line}" -p tcp --dport "${port}" -m conntrack --ctstate NEW,ESTABLISHED -j ACCEPT
            else
                iptables -A INPUT -p tcp --dport "${port}" -m conntrack --ctstate NEW,ESTABLISHED -j ACCEPT
            fi
        fi
    done
    if command -v netfilter-persistent >/dev/null 2>&1; then
        netfilter-persistent save
    elif [[ -d /etc/iptables ]]; then
        iptables-save >/etc/iptables/rules.v4
    fi
fi

echo "==> Installing relay service..."
install -d -m 0755 "${relay_install_directory}"
install -m 0755 "${relay_source_file}" "${relay_install_path}"

install -d -m 0700 "${relay_env_directory}"
umask 077
cat >"${relay_env_path}" <<EOF
LMSTUDIO_UPSTREAM=${lmstudio_upstream}
LMSTUDIO_MODEL=${lmstudio_model}
LMSTUDIO_API_KEY=${lmstudio_api_key}
PUBLIC_DOMAIN=${public_domain}
NETBIRD_SETUP_KEY=${netbird_setup_key}
NETBIRD_MANAGEMENT_URL=${netbird_management_url}
EOF
chmod 0600 "${relay_env_path}"
umask 022

cp "${service_template_file}" "${service_unit_path}"

systemctl daemon-reload
systemctl enable ullama-relay
systemctl restart ullama-relay

echo "==> Rendering ${caddyfile_path}..."
mkdir -p "$(dirname "${caddyfile_path}")"
sed \
    -e "s|__PUBLIC_DOMAIN__|${public_domain}|g" \
    "${caddy_template_file}" >"${caddyfile_path}"

caddy fmt --overwrite "${caddyfile_path}"
caddy validate --config "${caddyfile_path}"

echo "==> Enabling and starting Caddy (systemd)..."
systemctl enable caddy
systemctl restart caddy

# Install the phone's Termux SSH public key so the phone can reach this worker
# over SSH (e.g. to manage the relay or run commands remotely).
# Provide the key inline with --phone-ssh-key or via --phone-ssh-key-file.
if [[ -n "${phone_ssh_key_file:-}" ]]; then
    if [[ ! -f "${phone_ssh_key_file}" ]]; then
        echo "Error: phone SSH key file not found: ${phone_ssh_key_file}" >&2
        exit 1
    fi
    phone_ssh_key="$(tr -d '\r\n' < "${phone_ssh_key_file}")"
fi
if [[ -n "${phone_ssh_key:-}" ]]; then
    echo "==> Installing phone SSH key into authorized_keys..."
    for user_home in /home/ubuntu /root; do
        if [[ ! -d "${user_home}" ]] && [[ "${user_home}" != "/root" ]]; then
            continue
        fi
        mkdir -p "${user_home}/.ssh"
        chmod 700 "${user_home}/.ssh"
        printf '%s\n' "${phone_ssh_key}" >> "${user_home}/.ssh/authorized_keys"
        chmod 600 "${user_home}/.ssh/authorized_keys"
        if [[ "${user_home}" == "/home/ubuntu" && -n "$(command -v chown)" ]]; then
            chown -R ubuntu:ubuntu "${user_home}/.ssh" 2>/dev/null || true
        fi
    done
fi

echo ""
echo "Done! Your minimal Ullama relay is running."
echo ""
echo "  Public base URL:      https://${public_domain}"
echo "  Health check:         https://${public_domain}/health"
echo "  Chat completions URL: https://${public_domain}/v1/chat/completions"
echo ""
echo "Next steps:"
echo "  1. Ensure TCP ports 80 and 443 are allowed in your Oracle Cloud VCN Security List."
if [[ -z "${netbird_setup_key}" ]]; then
    echo "  2. Connect this VM to NetBird: sudo netbird up"
fi
echo "  3. Confirm local relay health: curl -s https://${public_domain}/health"
echo "  4. Check relay logs on this VM: sudo journalctl -u ullama-relay -f"
