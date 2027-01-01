#!/usr/bin/env python3
"""Minimal, leak-free, hardened relay between Caddy and LM Studio over NetBird.

Exposes only:
  - GET  /health               -> {"ok": true}
  - GET  /v1/examples          -> {"version": "...", "examples": [{"name", "sha256", "size"}]}
  - GET  /v1/examples/<name>   -> raw .ulam source (text/plain; charset=utf-8)
  - POST /v1/examples/submit   -> {"ok": true, "id", "name", "kind", "sha256"} (stored only, never published)
  - POST /v1/chat/completions  -> {"choices": [{"message": {"role": "assistant", "content": "..."}}]}

Hardening:
  - Per-client (IP or optional Bearer token) + global sliding-window rate limits (minute/hour/day)
  - Bounded IP tracking table to prevent memory exhaustion under IP spraying
  - Daily per-client and global LLM token budgets (persisted across restarts)
  - Total disk byte quota and file-count quota on submissions directory
  - In-memory manifest/SHA-256 cache keyed on (name, mtime_ns, size)
  - Per-connection read timeout (Slowloris defense)
  - Strict filename/body validation and sanitized errors/headers
"""

from collections import deque
from datetime import datetime, timezone
import hashlib
import hmac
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
STATE_DIR = Path(os.environ.get("STATE_DIR", "/var/lib/ullama-relay/state"))
USAGE_STATE_PATH = STATE_DIR / "usage.json"

MAX_SUBMISSIONS_BYTES = int(os.environ.get("MAX_SUBMISSIONS_BYTES", str(50 * 1024 * 1024)))
MAX_SUBMISSIONS_COUNT = int(os.environ.get("MAX_SUBMISSIONS_COUNT", "500"))

UPSTREAM_TIMEOUT_SECONDS = float(os.environ.get("UPSTREAM_TIMEOUT_SECONDS", "120"))
REQUEST_READ_TIMEOUT_SECONDS = float(os.environ.get("REQUEST_READ_TIMEOUT_SECONDS", "30"))
DEFAULT_TEMPERATURE = float(os.environ.get("DEFAULT_TEMPERATURE", "0.2"))
LISTEN_HOST = os.environ.get("LISTEN_HOST", "127.0.0.1")
LISTEN_PORT = int(os.environ.get("LISTEN_PORT", "8080"))
LMSTUDIO_UPSTREAM = os.environ.get("LMSTUDIO_UPSTREAM", "").rstrip("/")
LMSTUDIO_MODEL = os.environ.get("LMSTUDIO_MODEL", "").strip()
LMSTUDIO_API_KEY = os.environ.get("LMSTUDIO_API_KEY", "").strip()
LMSTUDIO_REASONING_EFFORT = os.environ.get("LMSTUDIO_REASONING_EFFORT", "none").strip()

# Optional comma-separated bearer tokens for per-account auth & quota.
# When empty, public unauthenticated mode is used (keyed by client IP).
RELAY_API_TOKENS = tuple(
    token.strip()
    for token in os.environ.get("RELAY_API_TOKENS", "").split(",")
    if token.strip()
)

RATE_LIMIT_PER_MINUTE = int(os.environ.get("RATE_LIMIT_PER_MINUTE", "10"))
RATE_LIMIT_PER_HOUR = int(os.environ.get("RATE_LIMIT_PER_HOUR", "100"))
RATE_LIMIT_PER_DAY = int(os.environ.get("RATE_LIMIT_PER_DAY", "300"))
GLOBAL_RATE_LIMIT_PER_MINUTE = int(os.environ.get("GLOBAL_RATE_LIMIT_PER_MINUTE", "30"))
GLOBAL_RATE_LIMIT_PER_DAY = int(os.environ.get("GLOBAL_RATE_LIMIT_PER_DAY", "1000"))

SUBMIT_RATE_LIMIT_PER_MINUTE = int(os.environ.get("SUBMIT_RATE_LIMIT_PER_MINUTE", "10"))
SUBMIT_RATE_LIMIT_PER_HOUR = int(os.environ.get("SUBMIT_RATE_LIMIT_PER_HOUR", "60"))
SUBMIT_RATE_LIMIT_PER_DAY = int(os.environ.get("SUBMIT_RATE_LIMIT_PER_DAY", "100"))
GLOBAL_SUBMIT_RATE_LIMIT_PER_MINUTE = int(os.environ.get("GLOBAL_SUBMIT_RATE_LIMIT_PER_MINUTE", "60"))
GLOBAL_SUBMIT_RATE_LIMIT_PER_DAY = int(os.environ.get("GLOBAL_SUBMIT_RATE_LIMIT_PER_DAY", "500"))

MAX_TRACKED_CLIENTS = int(os.environ.get("MAX_TRACKED_CLIENTS", "10000"))
MAX_CLIENT_TOKENS_PER_DAY = int(os.environ.get("MAX_CLIENT_TOKENS_PER_DAY", "250000"))
MAX_TOTAL_TOKENS_PER_DAY = int(os.environ.get("MAX_TOTAL_TOKENS_PER_DAY", "2000000"))
MAX_CONCURRENT_REQUESTS = int(os.environ.get("MAX_CONCURRENT_REQUESTS", "2"))

MINUTE_SECONDS = 60.0
HOUR_SECONDS = 3600.0
DAY_SECONDS = 86400.0
PRUNE_INTERVAL_SECONDS = 300.0


def utc_day_key() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%d")


def seconds_until_next_utc_day() -> int:
    now = datetime.now(timezone.utc)
    seconds_elapsed = now.hour * 3600 + now.minute * 60 + now.second
    return max(1, 86400 - seconds_elapsed)


class RateLimiter:
    """Thread-safe bounded in-memory sliding-window rate limiter (minute/hour/day)."""

    def __init__(
        self,
        per_client_minute: int,
        per_client_hour: int,
        per_client_day: int,
        global_minute: int,
        global_day: int,
        max_tracked_clients: int = MAX_TRACKED_CLIENTS,
    ) -> None:
        self.per_client_minute = per_client_minute
        self.per_client_hour = per_client_hour
        self.per_client_day = per_client_day
        self.global_minute = global_minute
        self.global_day = global_day
        self.max_tracked_clients = max(1, max_tracked_clients)
        self._lock = threading.Lock()
        self._client_requests: dict[str, deque[float]] = {}
        self._global_requests: deque[float] = deque()
        self._last_prune = time.monotonic()

    def _prune_old(self, timestamps: deque[float], cutoff: float) -> None:
        while timestamps and timestamps[0] <= cutoff:
            timestamps.popleft()

    def _prune_all(self, now: float) -> None:
        self._last_prune = now
        day_cutoff = now - DAY_SECONDS
        self._prune_old(self._global_requests, day_cutoff)
        stale_clients = []
        for client_id, timestamps in self._client_requests.items():
            self._prune_old(timestamps, day_cutoff)
            if not timestamps:
                stale_clients.append(client_id)
        for client_id in stale_clients:
            del self._client_requests[client_id]

    def _maybe_prune_all(self, now: float) -> None:
        if now - self._last_prune >= PRUNE_INTERVAL_SECONDS:
            self._prune_all(now)

    def _evict_if_full(self, now: float) -> None:
        if len(self._client_requests) < self.max_tracked_clients:
            return
        self._prune_all(now)
        if len(self._client_requests) < self.max_tracked_clients:
            return
        # Evict the client whose most recent request is oldest.
        oldest_client = min(
            self._client_requests.items(),
            key=lambda item: item[1][-1] if item[1] else -1.0,
        )[0]
        del self._client_requests[oldest_client]

    def allow(self, client_id: str) -> tuple[bool, int]:
        now = time.monotonic()
        minute_cutoff = now - MINUTE_SECONDS
        hour_cutoff = now - HOUR_SECONDS
        day_cutoff = now - DAY_SECONDS

        with self._lock:
            self._maybe_prune_all(now)

            self._prune_old(self._global_requests, day_cutoff)
            if len(self._global_requests) >= self.global_day:
                retry_after = max(1, int(DAY_SECONDS - (now - self._global_requests[0])) + 1)
                return False, retry_after

            global_minute_count = sum(1 for ts in self._global_requests if ts > minute_cutoff)
            if global_minute_count >= self.global_minute:
                oldest_global_recent = next(ts for ts in self._global_requests if ts > minute_cutoff)
                retry_after = max(1, int(MINUTE_SECONDS - (now - oldest_global_recent)) + 1)
                return False, retry_after

            if client_id not in self._client_requests:
                self._evict_if_full(now)
            timestamps = self._client_requests.setdefault(client_id, deque())
            self._prune_old(timestamps, day_cutoff)

            if len(timestamps) >= self.per_client_day:
                retry_after = max(1, int(DAY_SECONDS - (now - timestamps[0])) + 1)
                return False, retry_after

            hour_count = sum(1 for ts in timestamps if ts > hour_cutoff)
            if hour_count >= self.per_client_hour:
                oldest_hour = next(ts for ts in timestamps if ts > hour_cutoff)
                retry_after = max(1, int(HOUR_SECONDS - (now - oldest_hour)) + 1)
                return False, retry_after

            recent_count = sum(1 for ts in timestamps if ts > minute_cutoff)
            if recent_count >= self.per_client_minute:
                oldest_recent = next(ts for ts in timestamps if ts > minute_cutoff)
                retry_after = max(1, int(MINUTE_SECONDS - (now - oldest_recent)) + 1)
                return False, retry_after

            timestamps.append(now)
            self._global_requests.append(now)
            return True, 0


class TokenBudget:
    """Thread-safe daily per-client and global token budget, persisted to disk."""

    def __init__(
        self,
        per_client_daily_limit: int,
        global_daily_limit: int,
        state_path: Path | None = None,
        max_tracked_clients: int = MAX_TRACKED_CLIENTS,
    ) -> None:
        self.per_client_daily_limit = per_client_daily_limit
        self.global_daily_limit = global_daily_limit
        self.state_path = state_path
        self.max_tracked_clients = max(1, max_tracked_clients)
        self._lock = threading.Lock()
        self._day = utc_day_key()
        self._global_tokens = 0
        self._client_tokens: dict[str, int] = {}
        self._load()

    def _rollover_if_needed(self) -> None:
        today = utc_day_key()
        if today != self._day:
            self._day = today
            self._global_tokens = 0
            self._client_tokens = {}

    def _load(self) -> None:
        if not self.state_path or not self.state_path.is_file():
            return
        try:
            data = json.loads(self.state_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            return
        if not isinstance(data, dict) or data.get("day") != self._day:
            return
        global_tokens = data.get("global_tokens")
        if isinstance(global_tokens, int) and global_tokens >= 0:
            self._global_tokens = global_tokens
        clients = data.get("client_tokens")
        if isinstance(clients, dict):
            self._client_tokens = {
                str(k): int(v)
                for k, v in list(clients.items())[: self.max_tracked_clients]
                if isinstance(v, int) and v >= 0
            }

    def _save(self) -> None:
        if not self.state_path:
            return
        try:
            self.state_path.parent.mkdir(parents=True, exist_ok=True)
            payload = {
                "day": self._day,
                "global_tokens": self._global_tokens,
                "client_tokens": self._client_tokens,
            }
            atomic_write_bytes(
                self.state_path,
                json.dumps(payload, separators=(",", ":")).encode("utf-8"),
            )
        except OSError:
            logging.warning("Failed to persist token usage state")

    def check(self, client_id: str) -> tuple[bool, int]:
        with self._lock:
            self._rollover_if_needed()
            if self._global_tokens >= self.global_daily_limit:
                return False, seconds_until_next_utc_day()
            if self._client_tokens.get(client_id, 0) >= self.per_client_daily_limit:
                return False, seconds_until_next_utc_day()
            return True, 0

    def record(self, client_id: str, tokens: int) -> None:
        if tokens <= 0:
            return
        with self._lock:
            self._rollover_if_needed()
            self._global_tokens += tokens
            if (
                client_id not in self._client_tokens
                and len(self._client_tokens) >= self.max_tracked_clients
            ):
                # Drop lowest-usage client to keep dict bounded.
                lowest_key = min(self._client_tokens.items(), key=lambda item: item[1])[0]
                del self._client_tokens[lowest_key]
            self._client_tokens[client_id] = self._client_tokens.get(client_id, 0) + tokens
            self._save()


class SubmissionQuota:
    """Thread-safe total byte and file-count quota for SUBMISSIONS_DIR."""

    def __init__(
        self,
        submissions_dir: Path,
        max_bytes: int,
        max_count: int,
    ) -> None:
        self.submissions_dir = submissions_dir
        self.max_bytes = max_bytes
        self.max_count = max_count
        self._lock = threading.Lock()
        self._initialized = False
        self._total_bytes = 0
        self._total_count = 0

    def _scan_locked(self) -> None:
        total_bytes = 0
        total_count = 0
        if self.submissions_dir.is_dir():
            for entry in self.submissions_dir.iterdir():
                if not entry.is_file():
                    continue
                try:
                    stat_result = entry.stat()
                except OSError:
                    continue
                total_bytes += stat_result.st_size
                if entry.name.endswith(".ulam"):
                    total_count += 1
        self._total_bytes = total_bytes
        self._total_count = total_count
        self._initialized = True

    def reserve_and_store(
        self,
        examples_dir: Path,
        name: str,
        source: str,
        base_sha256: str | None,
        note: str,
    ) -> dict[str, object]:
        source_bytes = source.encode("utf-8")
        # Account for metadata JSON (~400 bytes + note).
        estimated_meta_bytes = 512 + len(note.encode("utf-8"))
        incoming_bytes = len(source_bytes) + estimated_meta_bytes

        with self._lock:
            if not self._initialized:
                self._scan_locked()
            if (
                self._total_count >= self.max_count
                or self._total_bytes + incoming_bytes > self.max_bytes
            ):
                # Re-scan once in case operator manually deleted old submissions.
                self._scan_locked()
                if (
                    self._total_count >= self.max_count
                    or self._total_bytes + incoming_bytes > self.max_bytes
                ):
                    raise RequestValidationError(507, "Submission storage full")

            result = store_submission(
                self.submissions_dir, examples_dir, name, source, base_sha256, note
            )
            self._total_count += 1
            self._total_bytes += incoming_bytes
            return result


class ExamplesCache:
    """In-memory cache for /v1/examples manifest and file SHA-256 digests."""

    def __init__(self, examples_dir: Path) -> None:
        self.examples_dir = examples_dir
        self._lock = threading.Lock()
        self._file_cache: dict[str, tuple[int, int, str]] = {}  # name -> (mtime_ns, size, sha256)
        self._manifest_sig: tuple[tuple[str, int, int], ...] | None = None
        self._manifest: dict[str, object] = {"version": "", "examples": []}

    def get_manifest(self) -> dict[str, object]:
        entries: list[tuple[int, str, int]] = []
        if self.examples_dir.is_dir():
            for entry in self.examples_dir.iterdir():
                if not entry.is_file() or not is_safe_ulam_filename(entry.name):
                    continue
                try:
                    st = entry.stat()
                except OSError:
                    continue
                entries.append((st.st_mtime_ns, entry.name, st.st_size))
        entries.sort(key=lambda item: (item[0], item[1]))
        signature = tuple((name, mtime_ns, size) for mtime_ns, name, size in entries)

        with self._lock:
            if signature == self._manifest_sig:
                return self._manifest

            examples_list: list[dict[str, object]] = []
            new_file_cache: dict[str, tuple[int, int, str]] = {}
            for mtime_ns, name, size in entries:
                cached = self._file_cache.get(name)
                if cached and cached[0] == mtime_ns and cached[1] == size:
                    digest = cached[2]
                else:
                    try:
                        data = (self.examples_dir / name).read_bytes()
                    except OSError:
                        continue
                    digest = hashlib.sha256(data).hexdigest()
                    size = len(data)
                new_file_cache[name] = (mtime_ns, size, digest)
                examples_list.append({"name": name, "sha256": digest, "size": size})

            version_input = json.dumps(
                examples_list, sort_keys=True, separators=(",", ":")
            ).encode("utf-8")
            version = hashlib.sha256(version_input).hexdigest()
            self._file_cache = new_file_cache
            self._manifest_sig = signature
            self._manifest = {"version": version, "examples": examples_list}
            return self._manifest


rate_limiter = RateLimiter(
    per_client_minute=RATE_LIMIT_PER_MINUTE,
    per_client_hour=RATE_LIMIT_PER_HOUR,
    per_client_day=RATE_LIMIT_PER_DAY,
    global_minute=GLOBAL_RATE_LIMIT_PER_MINUTE,
    global_day=GLOBAL_RATE_LIMIT_PER_DAY,
)
submit_rate_limiter = RateLimiter(
    per_client_minute=SUBMIT_RATE_LIMIT_PER_MINUTE,
    per_client_hour=SUBMIT_RATE_LIMIT_PER_HOUR,
    per_client_day=SUBMIT_RATE_LIMIT_PER_DAY,
    global_minute=GLOBAL_SUBMIT_RATE_LIMIT_PER_MINUTE,
    global_day=GLOBAL_SUBMIT_RATE_LIMIT_PER_DAY,
)
token_budget = TokenBudget(
    per_client_daily_limit=MAX_CLIENT_TOKENS_PER_DAY,
    global_daily_limit=MAX_TOTAL_TOKENS_PER_DAY,
    state_path=USAGE_STATE_PATH,
)
submission_quota = SubmissionQuota(
    submissions_dir=SUBMISSIONS_DIR,
    max_bytes=MAX_SUBMISSIONS_BYTES,
    max_count=MAX_SUBMISSIONS_COUNT,
)
examples_cache = ExamplesCache(EXAMPLES_DIR)
concurrency_semaphore = threading.BoundedSemaphore(MAX_CONCURRENT_REQUESTS)

CORS_HEADERS = {
    "Access-Control-Allow-Origin": "*",
    "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
    "Access-Control-Allow-Headers": "Content-Type, If-None-Match, Authorization",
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
    """Uncached helper retained for direct tests/CLI usage."""
    return ExamplesCache(examples_dir).get_manifest()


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


def validate_messages(payload: object) -> tuple[list[dict[str, object]], int]:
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

    return sanitized_messages, total_chars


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


def resolve_client_identity(
    headers: object,
    fallback_ip: str,
    allowed_tokens: tuple[str, ...] = RELAY_API_TOKENS,
) -> str | None:
    """Return a stable client ID (token hash when auth enabled, else IP), or None if unauthorized."""
    if allowed_tokens:
        auth_header = headers.get("Authorization", "").strip() if hasattr(headers, "get") else ""
        if not auth_header.startswith("Bearer "):
            return None
        supplied = auth_header[len("Bearer ") :].strip()
        for expected in allowed_tokens:
            if hmac.compare_digest(supplied, expected):
                token_id = hashlib.sha256(supplied.encode("utf-8")).hexdigest()[:16]
                return f"tok:{token_id}"
        return None
    return f"ip:{fallback_ip}"


class RelayHandler(BaseHTTPRequestHandler):
    server_version = ""
    sys_version = ""
    timeout = REQUEST_READ_TIMEOUT_SECONDS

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
        if not extra_headers or "Cache-Control" not in extra_headers:
            self.send_header("Cache-Control", "no-store")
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

    def get_client_id(self) -> str | None:
        return resolve_client_identity(self.headers, self.get_client_ip())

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
        manifest = examples_cache.get_manifest()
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
            client_id = self.get_client_id()
            if client_id is None:
                self.send_json(401, {"error": "Unauthorized"})
                return
            allowed, retry_after = submit_rate_limiter.allow(client_id)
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

        client_id = self.get_client_id()
        if client_id is None:
            self.send_json(401, {"error": "Unauthorized"})
            return
        allowed, retry_after = rate_limiter.allow(client_id)
        if not allowed:
            self.send_json(
                429,
                {"error": "Too many requests"},
                extra_headers={"Retry-After": str(retry_after)},
            )
            return
        budget_ok, budget_retry = token_budget.check(client_id)
        if not budget_ok:
            self.send_json(
                429,
                {"error": "Daily quota exceeded"},
                extra_headers={"Retry-After": str(budget_retry)},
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
            self._handle_chat_completion(client_id)
        finally:
            concurrency_semaphore.release()

    def _read_bounded_body(self, max_bytes: int) -> bytes | None:
        content_length_headers = self.headers.get_all("Content-Length") or []
        if len(content_length_headers) != 1:
            self.send_json(400, {"error": "Bad request"})
            return None
        try:
            content_length = int(content_length_headers[0])
        except ValueError:
            self.send_json(400, {"error": "Bad request"})
            return None
        if content_length <= 0:
            self.send_json(400, {"error": "Bad request"})
            return None
        if content_length > max_bytes:
            self.send_json(413, {"error": "Request too large"})
            return None
        try:
            raw_body = self.rfile.read(content_length)
        except TimeoutError:
            self.send_json(408, {"error": "Request timeout"})
            return None
        if len(raw_body) != content_length:
            self.send_json(400, {"error": "Bad request"})
            return None
        return raw_body

    def _handle_example_submit(self) -> None:
        raw_body = self._read_bounded_body(MAX_SUBMIT_BODY_BYTES)
        if raw_body is None:
            return

        try:
            payload = json.loads(raw_body.decode("utf-8"))
            name, source, base_sha256, note = validate_submission(payload)
            result = submission_quota.reserve_and_store(
                EXAMPLES_DIR, name, source, base_sha256, note
            )
        except RequestValidationError as validation_error:
            self.send_json(validation_error.status, {"error": validation_error.public_message})
            return
        except (UnicodeDecodeError, json.JSONDecodeError):
            self.send_json(400, {"error": "Bad request"})
            return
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

    def _handle_chat_completion(self, client_id: str) -> None:
        raw_body = self._read_bounded_body(MAX_BODY_BYTES)
        if raw_body is None:
            return

        try:
            payload = json.loads(raw_body.decode("utf-8"))
            sanitized_messages, total_chars = validate_messages(payload)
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

        total_tokens = cache_stats.get("total_tokens")
        if not isinstance(total_tokens, int) or isinstance(total_tokens, bool):
            prompt_tokens = cache_stats.get("prompt_tokens")
            completion_tokens = cache_stats.get("completion_tokens")
            if isinstance(prompt_tokens, int) and isinstance(completion_tokens, int):
                total_tokens = prompt_tokens + completion_tokens
            else:
                total_tokens = max(1, (total_chars + len(content)) // 4)
        token_budget.record(client_id, total_tokens)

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
    logging.info(
        "Relay listening on %s:%s (auth=%s max_submissions=%d/%dB daily_tokens=%d/%d)",
        LISTEN_HOST,
        LISTEN_PORT,
        "bearer" if RELAY_API_TOKENS else "ip",
        MAX_SUBMISSIONS_COUNT,
        MAX_SUBMISSIONS_BYTES,
        MAX_CLIENT_TOKENS_PER_DAY,
        MAX_TOTAL_TOKENS_PER_DAY,
    )
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
