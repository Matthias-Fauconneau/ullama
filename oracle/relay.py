#!/usr/bin/env python3
"""Minimal, leak-free relay between Caddy and LM Studio over NetBird.

Exposes only:
  - GET  /health               -> {"ok": true}
  - GET  /v1/examples          -> {"version": "...", "examples": [{"name", "sha256", "size"}]}
  - GET  /v1/examples/<name>   -> raw .ulam source (text/plain; charset=utf-8)
  - POST /v1/examples/submit   -> {"ok": true, "id", "name", "kind", "sha256"} (stored only, never published)
  - POST /v1/chat/completions  -> {"choices": [{"message": {"role": "assistant", "content": "..."}}]}

All client metadata, unknown JSON fields, upstream headers, model identifiers,
usage stats, and upstream error bodies are stripped before responding.
"""

from collections import deque
from datetime import datetime, timezone
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import logging
import os
from pathlib import Path
import re
import secrets
import sys
import threading
import time
import urllib.error
import urllib.request

ALLOWED_ROLES = {"system", "user", "assistant"}
ALLOWED_IMAGE_MIME_TYPES = {"image/webp", "image/jpeg", "image/png"}
SAFE_ULAM_FILENAME_RE = re.compile(r"^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,95}\.ulam$")
HEX_SHA256_RE = re.compile(r"^[0-9a-fA-F]{64}$")
MAX_MESSAGES = int(os.environ.get("MAX_MESSAGES", "40"))
MAX_MESSAGE_CHARS = int(os.environ.get("MAX_MESSAGE_CHARS", "120000"))
MAX_TOTAL_CHARS = int(os.environ.get("MAX_TOTAL_CHARS", "300000"))
MAX_IMAGE_DATA_URL_CHARS = int(os.environ.get("MAX_IMAGE_DATA_URL_CHARS", "2000000"))
MAX_BODY_BYTES = int(os.environ.get("MAX_BODY_BYTES", "4194304"))
MAX_SUBMIT_BODY_BYTES = int(os.environ.get("MAX_SUBMIT_BODY_BYTES", "524288"))
MAX_SUBMIT_SOURCE_CHARS = int(os.environ.get("MAX_SUBMIT_SOURCE_CHARS", "400000"))
MAX_SUBMIT_NOTE_CHARS = int(os.environ.get("MAX_SUBMIT_NOTE_CHARS", "1000"))
EXAMPLES_DIR = Path(os.environ.get("EXAMPLES_DIR", "/var/lib/ullama-relay/examples"))
SUBMISSIONS_DIR = Path(os.environ.get("SUBMISSIONS_DIR", "/var/lib/ullama-relay/submissions"))
UPSTREAM_TIMEOUT_SECONDS = float(os.environ.get("UPSTREAM_TIMEOUT_SECONDS", "120"))
DEFAULT_TEMPERATURE = float(os.environ.get("DEFAULT_TEMPERATURE", "0.2"))
LISTEN_HOST = os.environ.get("LISTEN_HOST", "127.0.0.1")
LISTEN_PORT = int(os.environ.get("LISTEN_PORT", "8080"))
LMSTUDIO_UPSTREAM = os.environ.get("LMSTUDIO_UPSTREAM", "").rstrip("/")
LMSTUDIO_MODEL = os.environ.get("LMSTUDIO_MODEL", "").strip()
LMSTUDIO_API_KEY = os.environ.get("LMSTUDIO_API_KEY", "").strip()
LMSTUDIO_REASONING_EFFORT = os.environ.get("LMSTUDIO_REASONING_EFFORT", "none").strip()

RATE_LIMIT_PER_MINUTE = int(os.environ.get("RATE_LIMIT_PER_MINUTE", "10"))
RATE_LIMIT_PER_HOUR = int(os.environ.get("RATE_LIMIT_PER_HOUR", "100"))
GLOBAL_RATE_LIMIT_PER_MINUTE = int(os.environ.get("GLOBAL_RATE_LIMIT_PER_MINUTE", "30"))
SUBMIT_RATE_LIMIT_PER_MINUTE = int(os.environ.get("SUBMIT_RATE_LIMIT_PER_MINUTE", "10"))
SUBMIT_RATE_LIMIT_PER_HOUR = int(os.environ.get("SUBMIT_RATE_LIMIT_PER_HOUR", "60"))
GLOBAL_SUBMIT_RATE_LIMIT_PER_MINUTE = int(os.environ.get("GLOBAL_SUBMIT_RATE_LIMIT_PER_MINUTE", "60"))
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
submit_rate_limiter = RateLimiter(
    per_ip_minute=SUBMIT_RATE_LIMIT_PER_MINUTE,
    per_ip_hour=SUBMIT_RATE_LIMIT_PER_HOUR,
    global_minute=GLOBAL_SUBMIT_RATE_LIMIT_PER_MINUTE,
)
concurrency_semaphore = threading.BoundedSemaphore(MAX_CONCURRENT_REQUESTS)

CORS_HEADERS = {
    "Access-Control-Allow-Origin": "*",
    "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
    "Access-Control-Allow-Headers": "Content-Type, If-None-Match",
    "Access-Control-Expose-Headers": "ETag",
}


def is_safe_ulam_filename(name: object) -> bool:
    return (
        isinstance(name, str)
        and ".." not in name
        and bool(SAFE_ULAM_FILENAME_RE.match(name))
    )


def normalize_etag(value: str | None) -> str:
    if not value:
        return ""
    cleaned = value.strip()
    if cleaned.startswith("W/"):
        cleaned = cleaned[2:].strip()
    if len(cleaned) >= 2 and cleaned[0] == '"' and cleaned[-1] == '"':
        cleaned = cleaned[1:-1]
    return cleaned


def etag_matches(if_none_match: str | None, current_etag: str) -> bool:
    if not if_none_match or not current_etag:
        return False
    for token in if_none_match.split(","):
        candidate = normalize_etag(token)
        if candidate == "*" or candidate == current_etag:
            return True
    return False


def build_examples_manifest(examples_dir: Path) -> dict[str, object]:
    entries_with_mtime: list[tuple[float, dict[str, object]]] = []
    if examples_dir.is_dir():
        for entry in examples_dir.iterdir():
            if not entry.is_file() or not is_safe_ulam_filename(entry.name):
                continue
            try:
                stat_result = entry.stat()
                content = entry.read_bytes()
            except OSError:
                continue
            digest = hashlib.sha256(content).hexdigest()
            entries_with_mtime.append(
                (
                    stat_result.st_mtime,
                    {
                        "name": entry.name,
                        "sha256": digest,
                        "size": len(content),
                    },
                )
            )
    entries_with_mtime.sort(key=lambda item: (item[0], str(item[1]["name"])))
    examples = [item[1] for item in entries_with_mtime]
    version_input = json.dumps(examples, sort_keys=True, separators=(",", ":")).encode("utf-8")
    version = hashlib.sha256(version_input).hexdigest()
    return {"version": version, "examples": examples}


def validate_submission(payload: object) -> tuple[str, str, str | None, str]:
    if not isinstance(payload, dict):
        raise RequestValidationError(400, "Bad request")

    name = payload.get("name")
    if not is_safe_ulam_filename(name):
        raise RequestValidationError(400, "Invalid filename")

    source = payload.get("source")
    if not isinstance(source, str) or not source.strip():
        raise RequestValidationError(400, "Empty source")
    if len(source) > MAX_SUBMIT_SOURCE_CHARS:
        raise RequestValidationError(413, "Request too large")

    raw_base_sha256 = payload.get("base_sha256")
    base_sha256: str | None = None
    if raw_base_sha256 is not None:
        if not isinstance(raw_base_sha256, str) or not HEX_SHA256_RE.match(raw_base_sha256):
            raise RequestValidationError(400, "Invalid base_sha256")
        base_sha256 = raw_base_sha256.lower()

    raw_note = payload.get("note", "")
    if raw_note is None:
        raw_note = ""
    if not isinstance(raw_note, str):
        raise RequestValidationError(400, "Invalid note")
    note = raw_note[:MAX_SUBMIT_NOTE_CHARS]

    return name, source, base_sha256, note


def atomic_write_bytes(target_path: Path, data: bytes) -> None:
    tmp_path = target_path.with_name(f".{target_path.name}.{secrets.token_hex(4)}.tmp")
    tmp_path.write_bytes(data)
    os.replace(tmp_path, target_path)


def store_submission(
    submissions_dir: Path,
    examples_dir: Path,
    name: str,
    source: str,
    base_sha256: str | None,
    note: str,
) -> dict[str, object]:
    submissions_dir.mkdir(parents=True, exist_ok=True)
    now = datetime.now(timezone.utc)
    timestamp = now.strftime("%Y%m%dT%H%M%SZ")
    short_id = secrets.token_hex(4)
    submission_id = f"{timestamp}_{short_id}"
    source_bytes = source.encode("utf-8")
    digest = hashlib.sha256(source_bytes).hexdigest()
    kind = "update" if (examples_dir / name).is_file() else "new"

    source_filename = f"{submission_id}_{name}"
    meta_filename = f"{source_filename}.meta.json"
    atomic_write_bytes(submissions_dir / source_filename, source_bytes)
    metadata = {
        "id": submission_id,
        "name": name,
        "kind": kind,
        "received_at": now.isoformat(),
        "sha256": digest,
        "base_sha256": base_sha256,
        "size": len(source_bytes),
        "note": note,
        "published": False,
        "file": source_filename,
    }
    atomic_write_bytes(
        submissions_dir / meta_filename,
        (json.dumps(metadata, indent=2) + "\n").encode("utf-8"),
    )
    return {
        "ok": True,
        "id": submission_id,
        "name": name,
        "kind": kind,
        "sha256": digest,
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


def extract_cache_stats(parsed: dict[str, object]) -> dict[str, int | float]:
    """Extract only safe numeric token/cache statistics from an upstream response."""
    stats: dict[str, int | float] = {}
    usage = parsed.get("usage")
    if isinstance(usage, dict):
        for field in ("prompt_tokens", "completion_tokens", "total_tokens"):
            value = usage.get(field)
            if isinstance(value, int) and not isinstance(value, bool):
                stats[field] = value
        prompt_details = usage.get("prompt_tokens_details")
        if isinstance(prompt_details, dict):
            cached = prompt_details.get("cached_tokens")
            if isinstance(cached, int) and not isinstance(cached, bool):
                stats["cached_tokens"] = cached
        completion_details = usage.get("completion_tokens_details")
        if isinstance(completion_details, dict):
            reasoning = completion_details.get("reasoning_tokens")
            if isinstance(reasoning, int) and not isinstance(reasoning, bool):
                stats["reasoning_tokens"] = reasoning
    lmstudio_stats = parsed.get("stats")
    if isinstance(lmstudio_stats, dict):
        for field in ("time_to_first_token", "tokens_per_second", "generation_time"):
            value = lmstudio_stats.get(field)
            if isinstance(value, (int, float)) and not isinstance(value, bool):
                stats[field] = round(float(value), 3)
    timings = parsed.get("timings")
    if isinstance(timings, dict):
        cache_n = timings.get("cache_n")
        if isinstance(cache_n, int) and not isinstance(cache_n, bool):
            stats.setdefault("cached_tokens", cache_n)
            stats["cache_n"] = cache_n
        for field in ("prompt_n", "predicted_n"):
            value = timings.get(field)
            if isinstance(value, int) and not isinstance(value, bool):
                stats[field] = value
        for field in ("prompt_ms", "predicted_ms"):
            value = timings.get(field)
            if isinstance(value, (int, float)) and not isinstance(value, bool):
                stats[field] = round(float(value), 1)
    return stats


def call_lmstudio(sanitized_messages: list[dict[str, object]]) -> tuple[str, dict[str, int | float]]:
    upstream_payload: dict[str, object] = {
        "messages": sanitized_messages,
        "temperature": DEFAULT_TEMPERATURE,
        "stream": False,
    }
    if LMSTUDIO_REASONING_EFFORT:
        upstream_payload["reasoning_effort"] = LMSTUDIO_REASONING_EFFORT
    if LMSTUDIO_MODEL:
        upstream_payload["model"] = LMSTUDIO_MODEL

    encoded_body = json.dumps(upstream_payload).encode("utf-8")
    headers = {"Content-Type": "application/json"}
    if LMSTUDIO_API_KEY:
        headers["Authorization"] = f"Bearer {LMSTUDIO_API_KEY}"
    request = urllib.request.Request(
        url=f"{LMSTUDIO_UPSTREAM}/api/v0/chat/completions",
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

    return content, extract_cache_stats(parsed)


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
        if self.path == "/v1/examples":
            self._handle_examples_manifest()
            return
        if self.path.startswith("/v1/examples/"):
            raw_name = self.path[len("/v1/examples/") :]
            self._handle_example_file(raw_name)
            return
        self.send_json(404, {"error": "Not found"})

    def _handle_examples_manifest(self) -> None:
        manifest = build_examples_manifest(EXAMPLES_DIR)
        version = str(manifest["version"])
        if etag_matches(self.headers.get("If-None-Match"), version):
            self.send_response(304)
            self.send_header("ETag", f'"{version}"')
            self.send_header("Cache-Control", "no-cache")
            for header_name, header_value in CORS_HEADERS.items():
                self.send_header(header_name, header_value)
            self.end_headers()
            return
        self.send_json(
            200,
            manifest,
            extra_headers={
                "ETag": f'"{version}"',
                "Cache-Control": "no-cache",
            },
        )

    def _handle_example_file(self, name: str) -> None:
        if not is_safe_ulam_filename(name):
            self.send_json(404, {"error": "Not found"})
            return
        file_path = EXAMPLES_DIR / name
        if not file_path.is_file():
            self.send_json(404, {"error": "Not found"})
            return
        try:
            data = file_path.read_bytes()
        except OSError:
            self.send_json(500, {"error": "Server error"})
            return
        digest = hashlib.sha256(data).hexdigest()
        if etag_matches(self.headers.get("If-None-Match"), digest):
            self.send_response(304)
            self.send_header("ETag", f'"{digest}"')
            self.send_header("Cache-Control", "public, max-age=300")
            for header_name, header_value in CORS_HEADERS.items():
                self.send_header(header_name, header_value)
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("ETag", f'"{digest}"')
        self.send_header("Cache-Control", "public, max-age=300")
        self.send_header("X-Content-Type-Options", "nosniff")
        for header_name, header_value in CORS_HEADERS.items():
            self.send_header(header_name, header_value)
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self) -> None:
        if self.path == "/v1/examples/submit":
            client_ip = self.get_client_ip()
            allowed, retry_after = submit_rate_limiter.allow(client_ip)
            if not allowed:
                self.send_json(
                    429,
                    {"error": "Too many requests"},
                    extra_headers={"Retry-After": str(retry_after)},
                )
                return
            self._handle_example_submit()
            return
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

    def _handle_example_submit(self) -> None:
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
        if content_length > MAX_SUBMIT_BODY_BYTES:
            self.send_json(413, {"error": "Request too large"})
            return

        raw_body = self.rfile.read(content_length)
        if len(raw_body) != content_length:
            self.send_json(400, {"error": "Bad request"})
            return

        try:
            payload = json.loads(raw_body.decode("utf-8"))
            name, source, base_sha256, note = validate_submission(payload)
        except RequestValidationError as validation_error:
            self.send_json(validation_error.status, {"error": validation_error.public_message})
            return
        except (UnicodeDecodeError, json.JSONDecodeError):
            self.send_json(400, {"error": "Bad request"})
            return

        try:
            result = store_submission(
                SUBMISSIONS_DIR, EXAMPLES_DIR, name, source, base_sha256, note
            )
        except OSError:
            logging.exception("Failed to store submission")
            self.send_json(500, {"error": "Server error"})
            return

        logging.info(
            "Stored submission id=%s name=%s kind=%s size=%d",
            result["id"],
            result["name"],
            result["kind"],
            len(source.encode("utf-8")),
        )
        self.send_json(201, result)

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
            content, cache_stats = call_lmstudio(sanitized_messages)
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

        response_body: dict[str, object] = {
            "choices": [{"message": {"role": "assistant", "content": content}}],
        }
        if cache_stats:
            response_body["usage"] = cache_stats
            logging.info("Upstream cache stats: %s", json.dumps(cache_stats, separators=(",", ":")))
        self.send_json(200, response_body)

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
