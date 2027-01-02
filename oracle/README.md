# Ullama Relay (Oracle Cloud Always Free + NetBird + Caddy)

Zero-cost HTTPS relay running on an Oracle Cloud Always Free VM that exposes a minimal, leak-free API to Ullama and forwards validated requests over a private **NetBird** mesh to **LM Studio**.

```text
Ullama App (Android)
        │  HTTPS (443, automatic Let's Encrypt via Caddy)
        ▼
Caddy  (strips Server/Via headers, routes only /health and /v1/chat/completions)
        │  127.0.0.1:8080
        ▼
relay.py  (Python stdlib systemd service, validates & sanitizes JSON)
        │  Encrypted WireGuard mesh (NetBird)
        ▼
Your Machine running LM Studio  (http://<netbird-ip>:1234)
```

---

## 1. Prerequisites

### A. Oracle Cloud Always Free VM
- Create an Ubuntu 24.04 or 22.04 Always Free instance (`VM.Standard.E2.1.Micro` or `VM.Standard.A1.Flex`).
- Assign a public IPv4 address.
- In **Networking → Virtual Cloud Networks → Security Lists → Default Security List**, add **Ingress Rules** for:
  - Source CIDR: `0.0.0.0/0`, Protocol: `TCP`, Destination Port: `80`
  - Source CIDR: `0.0.0.0/0`, Protocol: `TCP`, Destination Port: `443`

> Note: Oracle Cloud Ubuntu images also block non-SSH ports in the local `iptables` firewall. `setup.sh` opens ports `80` and `443` automatically and persists them when `netfilter-persistent` or `/etc/iptables/rules.v4` is present.

### B. LM Studio over NetBird
1. Install and sign in to NetBird on the machine running LM Studio.
2. In LM Studio's **Local Server** settings:
   - Load the model you want Ullama to use.
   - Bind to `0.0.0.0` (or your NetBird interface IP) on port `1234`.
   - Start the server.
3. Note that machine's NetBird IP (e.g. `100.64.0.10`) or NetBird DNS name.
4. In your NetBird dashboard, ensure an access control policy allows the Oracle relay peer to reach the LM Studio peer on **TCP `1234`**.
5. (Recommended) Create a one-time **NetBird Setup Key** so `setup.sh` can enroll the VM non-interactively.

---

## 2. Deploy the Relay

Copy the `oracle/` directory to your Oracle Cloud VM (or clone this repo), then run:

```bash
chmod +x oracle/setup.sh
sudo ./oracle/setup.sh \
  --lmstudio-upstream http://100.64.0.10:1234 \
  --netbird-setup-key <YOUR_NETBIRD_SETUP_KEY>
```

### Options

| Flag | Environment Variable | Description |
| --- | --- | --- |
| `--lmstudio-upstream` | `LMSTUDIO_UPSTREAM` | **Required.** Base URL of LM Studio over NetBird (e.g. `http://100.64.0.10:1234`). |
| `--lmstudio-api-key` | `LMSTUDIO_API_KEY` | Optional. Server-side `Authorization: Bearer <key>` token for LM Studio. Stored in `/etc/ullama-relay/env` (`0600`) and never exposed to clients. |
| `--lmstudio-model` | `LMSTUDIO_MODEL` | Optional. Server-side LM Studio model identifier. Never exposed to clients. |
| `--domain` | `PUBLIC_DOMAIN` | Optional. Custom domain pointed at the VM's public IP. Defaults to `<public-ip>.sslip.io`. |
| `--netbird-setup-key` | `NETBIRD_SETUP_KEY` | Optional. Enrolls the VM in NetBird automatically. If omitted, run `sudo netbird up` afterward. |
| `--netbird-management-url` | `NETBIRD_MANAGEMENT_URL` | Optional. Management URL for a self-hosted NetBird server. |
| `--phone-ssh-key` | `PHONE_SSH_KEY` | Optional. The phone's Termux SSH public key. Installed into this worker's `~ubuntu/.ssh/authorized_keys` (and `/root/.ssh/authorized_keys`) so the phone can reach the worker over SSH. |
| `--phone-ssh-key-file` | `PHONE_SSH_KEY_FILE` | Optional. Path to a file containing the phone's SSH public key. |

### Getting the phone's public key

`adb shell` runs as Android's `shell` user and cannot read Termux's app-private
data (`/data/data/com.termux/files/...`) on a non-rooted phone, so you must copy
the key directly from Termux:

On the phone (Termux), create a key if you don't have one:

```bash
ssh-keygen -t ed25519 -f ~/.ssh/id_ed25519 -N ''
```

Pull the public key to your host over the phone's Termux sshd:

```bash
./scripts/phone-ssh-key.sh
```

Defaults to `u0_a602@Pixel-7-Pro.fritz.box:8022` (from AGENTS.md). Override with
`PHONE_HOST`, `PHONE_SSH_PORT`, `SSH_USER` if needed.

Or copy it to a file:

```bash
./scripts/phone-ssh-key.sh > ./phone_key.pub
```

Then deploy (or update) the worker with the key:

```bash
sudo ./oracle/setup.sh \
  --phone-ssh-key "$(cat ./phone_key.pub)"
```

The script merges with the existing `/etc/ullama-relay/env`, so you only need to pass
`--phone-ssh-key` on subsequent runs — previously set values (`--lmstudio-upstream`,
`--netbird-setup-key`, etc.) are preserved. On the very first run you still need to
provide `--lmstudio-upstream` (or `LMSTUDIO_UPSTREAM`).

Afterward the phone can SSH into the worker as the `ubuntu` user:

```bash
ssh ubuntu@<worker-ip>
```

---

## 3. Simplified Public API

Only two endpoints are exposed publicly (no authentication header, matching [`cloudflare/`](../cloudflare/README.md)):

| Method | Path | Response |
| --- | --- | --- |
| `GET` | `/health` | `{"ok":true}` |
| `POST` | `/v1/chat/completions` | `{"choices":[{"message":{"role":"assistant","content":"..."}}]}` |
| `OPTIONS` | `/health`, `/v1/chat/completions` | `204` CORS preflight |

Everything else (including `/v1/models`, `/health/upstream`, and unknown paths) returns `404 {"error":"Not found"}`.

### What is stripped / hidden
- **Request side:** Only `messages` (`1..8` items, `role` in `system`/`user`/`assistant`, string `content`, capped at `128KB` total body). Client-supplied `model`, `models`, `temperature`, `stream`, `tools`, `Authorization`, and other headers/fields are dropped.
- **Response side:** Returns only `choices[0].message.{role,content}`. Strips `model`, `id`, `usage`, `created`, `system_fingerprint`, `timings`, and all upstream headers (`Server`, `Via`, etc.).
- **Error side:** Upstream failures, stack traces, and NetBird details are logged only on the VM (`journalctl -u ullama-relay`). Clients receive generic messages:
  - `400 {"error":"Bad request"}`
  - `404 {"error":"Not found"}`
  - `413 {"error":"Request too large"}`
  - `429 {"error":"Too many requests"}` (with `Retry-After`)
  - `502 {"error":"Upstream error"}`
  - `504 {"error":"Upstream timeout"}`
  - `500 {"error":"Server error"}`

### Rate limiting
`POST /v1/chat/completions` enforces in-memory sliding-window limits and a concurrency cap (configurable via environment variables in `/etc/systemd/system/ullama-relay.service`):

| Environment Variable | Default | Purpose |
| --- | --- | --- |
| `RATE_LIMIT_PER_MINUTE` | `10` | Max requests per client IP per minute |
| `RATE_LIMIT_PER_HOUR` | `100` | Max requests per client IP per hour |
| `GLOBAL_RATE_LIMIT_PER_MINUTE` | `30` | Max total requests per minute across all clients |
| `MAX_CONCURRENT_REQUESTS` | `2` | Max simultaneous requests forwarded to LM Studio |

Caddy overwrites `X-Real-IP` with `{remote_host}` so clients cannot spoof their IP via `X-Forwarded-For`. `/health` is exempt from these limits.

---

## 4. Verify

```bash
# 1. Relay health check
curl -i https://<your-domain>/health

# 2. Confirm /v1/models is not exposed
curl -i https://<your-domain>/v1/models

# 3. Test a chat completion
curl -s https://<your-domain>/v1/chat/completions \
  -H "Content-Type: application/json" \
  -d '{
    "messages": [{"role": "user", "content": "Say hello in one short sentence."}]
  }'
```

---

## 5. Operations & Troubleshooting

```bash
# Check NetBird mesh status and peer connectivity
sudo netbird status -d

# Check relay service logs (includes upstream error details)
sudo systemctl status ullama-relay
sudo journalctl -u ullama-relay -f

# Check Caddy service and logs (TLS certificates)
sudo systemctl status caddy
sudo journalctl -u caddy -f

# Test LM Studio directly from the Oracle VM
curl -v http://<lmstudio-netbird-ip>:1234/v1/models
```

- **TLS certificate fails to issue:** Confirm TCP ports `80` and `443` are open in both the Oracle VCN Security List and the VM firewall, and that `--domain` resolves to the VM's public IP.
- **Clients get `502 {"error":"Upstream error"}`:** Check `sudo journalctl -u ullama-relay -n 50` and `sudo netbird status -d`, verify your NetBird ACL allows TCP `1234`, and confirm LM Studio's Local Server is bound to `0.0.0.0` (not `127.0.0.1`).
