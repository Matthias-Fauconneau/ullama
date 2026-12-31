#!/usr/bin/env python3
"""Minimal, leak-free relay between Caddy and LM Studio over NetBird.

Exposes only:
  - GET  /health               -> {"ok": true}
  - POST /v1/chat/completions  -> {"choices": [{"message": {"role": "assistant", "content": "..."}}]}

All client metadata, unknown JSON fields, upstream headers, model identifiers,
usage stats, and upstream error bodies are stripped before responding.
"""

from collections import deque
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import logging
import os
import sys
import threading
import time
import urllib.error
import urllib.request

ALLOWED_ROLES = {"system", "user", "assistant"}
ALLOWED_IMAGE_MIME_TYPES = {"image/webp", "image/jpeg", "image/png"}
MAX_MESSAGES = int(os.environ.get("MAX_MESSAGES", "40"))
MAX_MESSAGE_CHARS = int(os.environ.get("MAX_MESSAGE_CHARS", "120000"))
MAX_TOTAL_CHARS = int(os.environ.get("MAX_TOTAL_CHARS", "300000"))
MAX_IMAGE_DATA_URL_CHARS = int(os.environ.get("MAX_IMAGE_DATA_URL_CHARS", "2000000"))
MAX_BODY_BYTES = int(os.environ.get("MAX_BODY_BYTES", "4194304"))
UPSTREAM_TIMEOUT_SECONDS = float(os.environ.get("UPSTREAM_TIMEOUT_SECONDS", "120"))
DEFAULT_TEMPERATURE = float(os.environ.get("DEFAULT_TEMPERATURE", "0.2"))
LISTEN_HOST = os.environ.get("LISTEN_HOST", "127.0.0.1")
LISTEN_PORT = int(os.environ.get("LISTEN_PORT", "8080"))
LMSTUDIO_UPSTREAM = os.environ.get("LMSTUDIO_UPSTREAM", "").rstrip("/")
LMSTUDIO_MODEL = os.environ.get("LMSTUDIO_MODEL", "").strip()
LMSTUDIO_API_KEY = os.environ.get("LMSTUDIO_API_KEY", "").strip()

RATE_LIMIT_PER_MINUTE = int(os.environ.get("RATE_LIMIT_PER_MINUTE", "10"))
RATE_LIMIT_PER_HOUR = int(os.environ.get("RATE_LIMIT_PER_HOUR", "100"))
GLOBAL_RATE_LIMIT_PER_MINUTE = int(os.environ.get("GLOBAL_RATE_LIMIT_PER_MINUTE", "30"))
MAX_CONCURRENT_REQUESTS = int(os.environ.get("MAX_CONCURRENT_REQUESTS", "2"))

MINUTE_SECONDS = 60.0
HOUR_SECONDS = 3600.0
PRUNE_INTERVAL_SECONDS = 300.0


class RateLimiter:
    """Thread-safe in-memory sliding-window rate limiter."""

    def __init__(
        self,
        per_ip_minute: int,
        per_ip_hour: int,
        global_minute: int,
    ) -> None:
        self.per_ip_minute = per_ip_minute
        self.per_ip_hour = per_ip_hour
        self.global_minute = global_minute
        self._lock = threading.Lock()
        self._ip_requests: dict[str, deque[float]] = {}
        self._global_requests: deque[float] = deque()
        self._last_prune = time.monotonic()

    def _prune_old(self, timestamps: deque[float], cutoff: float) -> None:
        while timestamps and timestamps[0] <= cutoff:
            timestamps.popleft()

    def _maybe_prune_all(self, now: float) -> None:
        if now - self._last_prune < PRUNE_INTERVAL_SECONDS:
            return
        self._last_prune = now
        hour_cutoff = now - HOUR_SECONDS
        stale_ips = []
        for ip_address, timestamps in self._ip_requests.items():
            self._prune_old(timestamps, hour_cutoff)
            if not timestamps:
                stale_ips.append(ip_address)
        for ip_address in stale_ips:
            del self._ip_requests[ip_address]

    def allow(self, ip_address: str) -> tuple[bool, int]:
        now = time.monotonic()
        minute_cutoff = now - MINUTE_SECONDS
        hour_cutoff = now - HOUR_SECONDS

        with self._lock:
            self._maybe_prune_all(now)

            self._prune_old(self._global_requests, minute_cutoff)
            if len(self._global_requests) >= self.global_minute:
                retry_after = max(1, int(MINUTE_SECONDS - (now - self._global_requests[0])) + 1)
                return False, retry_after

            timestamps = self._ip_requests.setdefault(ip_address, deque())
            self._prune_old(timestamps, hour_cutoff)

            if len(timestamps) >= self.per_ip_hour:
                retry_after = max(1, int(HOUR_SECONDS - (now - timestamps[0])) + 1)
                return False, retry_after

            recent_count = sum(1 for ts in timestamps if ts > minute_cutoff)
            if recent_count >= self.per_ip_minute:
                oldest_recent = next(ts for ts in timestamps if ts > minute_cutoff)
                retry_after = max(1, int(MINUTE_SECONDS - (now - oldest_recent)) + 1)
                return False, retry_after

            timestamps.append(now)
            self._global_requests.append(now)
            return True, 0


rate_limiter = RateLimiter(
    per_ip_minute=RATE_LIMIT_PER_MINUTE,
    per_ip_hour=RATE_LIMIT_PER_HOUR,
    global_minute=GLOBAL_RATE_LIMIT_PER_MINUTE,
)
concurrency_semaphore = threading.BoundedSemaphore(MAX_CONCURRENT_REQUESTS)

CORS_HEADERS = {
    "Access-Control-Allow-Origin": "*",
    "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
    "Access-Control-Allow-Headers": "Content-Type",
}


class RequestValidationError(Exception):
    def __init__(self, status: int, public_message: str) -> None:
        super().__init__(public_message)
        self.status = status
        self.public_message = public_message


def sanitize_content(content: object) -> tuple[object, int]:
    """Validate message content (plain string or text + data-URL image parts)."""
    if isinstance(content, str):
        if len(content) > MAX_MESSAGE_CHARS:
            raise RequestValidationError(413, "Request too large")
        return content, len(content)

    if not isinstance(content, list) or len(content) == 0 or len(content) > 12:
        raise RequestValidationError(400, "Bad request")

    sanitized_parts: list[dict[str, object]] = []
    text_chars = 0
    for part in content:
        if not isinstance(part, dict):
            raise RequestValidationError(400, "Bad request")
        part_type = part.get("type")
        if part_type == "text":
            text = part.get("text")
            if not isinstance(text, str):
                raise RequestValidationError(400, "Bad request")
            if len(text) > MAX_MESSAGE_CHARS:
                raise RequestValidationError(413, "Request too large")
            text_chars += len(text)
            sanitized_parts.append({"type": "text", "text": text})
        elif part_type == "image_url":
            image_url = part.get("image_url")
            if not isinstance(image_url, dict):
                raise RequestValidationError(400, "Bad request")
            url = image_url.get("url")
            if not isinstance(url, str) or not url.startswith("data:"):
                raise RequestValidationError(400, "Bad request")
            if len(url) > MAX_IMAGE_DATA_URL_CHARS:
                raise RequestValidationError(413, "Request too large")
            header, separator, encoded = url.partition(",")
            if not separator or not header.endswith(";base64") or not encoded:
                raise RequestValidationError(400, "Bad request")
            mime_type = header[len("data:") : -len(";base64")]
            if mime_type not in ALLOWED_IMAGE_MIME_TYPES:
                raise RequestValidationError(400, "Bad request")
            sanitized_parts.append({"type": "image_url", "image_url": {"url": url}})
        else:
            raise RequestValidationError(400, "Bad request")

    if text_chars > MAX_MESSAGE_CHARS:
        raise RequestValidationError(413, "Request too large")
    return sanitized_parts, text_chars


def validate_messages(payload: object) -> list[dict[str, object]]:
    if not isinstance(payload, dict):
        raise RequestValidationError(400, "Bad request")

    raw_messages = payload.get("messages")
    if not isinstance(raw_messages, list) or len(raw_messages) == 0 or len(raw_messages) > MAX_MESSAGES:
        raise RequestValidationError(400, "Bad request")

    sanitized_messages: list[dict[str, object]] = []
    total_chars = 0
    for message in raw_messages:
        if not isinstance(message, dict):
            raise RequestValidationError(400, "Bad request")
        role = message.get("role")
        if role not in ALLOWED_ROLES:
            raise RequestValidationError(400, "Bad request")
        sanitized_content, message_chars = sanitize_content(message.get("content"))
        total_chars += message_chars
        if total_chars > MAX_TOTAL_CHARS:
            raise RequestValidationError(413, "Request too large")
        sanitized_messages.append({"role": role, "content": sanitized_content})

    return sanitized_messages


def call_lmstudio(sanitized_messages: list[dict[str, object]]) -> str:
    upstream_payload: dict[str, object] = {
        "messages": sanitized_messages,
        "temperature": DEFAULT_TEMPERATURE,
        "stream": False,
    }
    if LMSTUDIO_MODEL:
        upstream_payload["model"] = LMSTUDIO_MODEL

    encoded_body = json.dumps(upstream_payload).encode("utf-8")
    headers = {"Content-Type": "application/json"}
    if LMSTUDIO_API_KEY:
        headers["Authorization"] = f"Bearer {LMSTUDIO_API_KEY}"
    request = urllib.request.Request(
        url=f"{LMSTUDIO_UPSTREAM}/v1/chat/completions",
        data=encoded_body,
        headers=headers,
        method="POST",
    )
    with urllib.request.urlopen(request, timeout=UPSTREAM_TIMEOUT_SECONDS) as response:
        raw_response = response.read()

    parsed = json.loads(raw_response.decode("utf-8"))
    if not isinstance(parsed, dict):
        raise ValueError("upstream response is not a JSON object")

    choices = parsed.get("choices")
    if not isinstance(choices, list) or len(choices) == 0:
        raise ValueError("upstream response missing choices")

    first_choice = choices[0]
    if not isinstance(first_choice, dict):
        raise ValueError("upstream choice is not an object")

    message = first_choice.get("message")
    if not isinstance(message, dict):
        raise ValueError("upstream choice missing message")

    content = message.get("content")
    if not isinstance(content, str) or not content:
        raise ValueError("upstream message missing text content")

    return content


class RelayHandler(BaseHTTPRequestHandler):
    server_version = ""
    sys_version = ""

    def log_message(self, format: str, *args: object) -> None:
        logging.info("%s", format % args)

    def send_json(
        self,
        status: int,
        body: dict[str, object],
        extra_headers: dict[str, str] | None = None,
    ) -> None:
        encoded = json.dumps(body, separators=(",", ":")).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(encoded)))
        self.send_header("X-Content-Type-Options", "nosniff")
        for header_name, header_value in CORS_HEADERS.items():
            self.send_header(header_name, header_value)
        if extra_headers:
            for header_name, header_value in extra_headers.items():
                self.send_header(header_name, header_value)
        self.end_headers()
        self.wfile.write(encoded)

    def get_client_ip(self) -> str:
        real_ip = self.headers.get("X-Real-IP", "").strip()
        if real_ip:
            return real_ip
        return self.client_address[0]

    def do_OPTIONS(self) -> None:
        self.send_response(204)
        for header_name, header_value in CORS_HEADERS.items():
            self.send_header(header_name, header_value)
        self.end_headers()

    def do_GET(self) -> None:
        if self.path == "/health":
            self.send_json(200, {"ok": True})
            return
        self.send_json(404, {"error": "Not found"})

    def do_POST(self) -> None:
        if self.path != "/v1/chat/completions":
            self.send_json(404, {"error": "Not found"})
            return

        client_ip = self.get_client_ip()
        allowed, retry_after = rate_limiter.allow(client_ip)
        if not allowed:
            self.send_json(
                429,
                {"error": "Too many requests"},
                extra_headers={"Retry-After": str(retry_after)},
            )
            return

        if not concurrency_semaphore.acquire(blocking=False):
            self.send_json(
                429,
                {"error": "Too many requests"},
                extra_headers={"Retry-After": "5"},
            )
            return

        try:
            self._handle_chat_completion()
        finally:
            concurrency_semaphore.release()

    def _handle_chat_completion(self) -> None:
        content_length_header = self.headers.get("Content-Length")
        if content_length_header is None:
            self.send_json(400, {"error": "Bad request"})
            return
        try:
            content_length = int(content_length_header)
        except ValueError:
            self.send_json(400, {"error": "Bad request"})
            return
        if content_length <= 0:
            self.send_json(400, {"error": "Bad request"})
            return
        if content_length > MAX_BODY_BYTES:
            self.send_json(413, {"error": "Request too large"})
            return

        raw_body = self.rfile.read(content_length)
        if len(raw_body) != content_length:
            self.send_json(400, {"error": "Bad request"})
            return

        try:
            payload = json.loads(raw_body.decode("utf-8"))
            sanitized_messages = validate_messages(payload)
        except RequestValidationError as validation_error:
            self.send_json(validation_error.status, {"error": validation_error.public_message})
            return
        except (UnicodeDecodeError, json.JSONDecodeError):
            self.send_json(400, {"error": "Bad request"})
            return

        try:
            content = call_lmstudio(sanitized_messages)
        except TimeoutError:
            logging.warning("Upstream request timed out")
            self.send_json(504, {"error": "Upstream timeout"})
            return
        except urllib.error.HTTPError as http_error:
            logging.warning("Upstream returned HTTP %s", http_error.code)
            self.send_json(502, {"error": "Upstream error"})
            return
        except urllib.error.URLError as url_error:
            if isinstance(url_error.reason, TimeoutError):
                logging.warning("Upstream request timed out")
                self.send_json(504, {"error": "Upstream timeout"})
            else:
                logging.warning("Upstream connection failed: %s", url_error.reason)
                self.send_json(502, {"error": "Upstream error"})
            return
        except (UnicodeDecodeError, json.JSONDecodeError, ValueError) as parse_error:
            logging.warning("Invalid upstream response: %s", parse_error)
            self.send_json(502, {"error": "Upstream error"})
            return
        except Exception:
            logging.exception("Unexpected relay error")
            self.send_json(500, {"error": "Server error"})
            return

        self.send_json(
            200,
            {"choices": [{"message": {"role": "assistant", "content": content}}]},
        )

    def version_string(self) -> str:
        return ""


def main() -> int:
    logging.basicConfig(
        level=logging.INFO,
        format="%(levelname)s %(message)s",
        stream=sys.stderr,
    )
    if not LMSTUDIO_UPSTREAM or not (
        LMSTUDIO_UPSTREAM.startswith("http://") or LMSTUDIO_UPSTREAM.startswith("https://")
    ):
        logging.error("LMSTUDIO_UPSTREAM must be set to an http:// or https:// URL")
        return 1

    server = ThreadingHTTPServer((LISTEN_HOST, LISTEN_PORT), RelayHandler)
    logging.info("Relay listening on %s:%s", LISTEN_HOST, LISTEN_PORT)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
