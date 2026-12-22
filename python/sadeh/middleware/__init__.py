"""Rust-native built-in middleware descriptors for Sadeh.

Each factory returns a lightweight descriptor passed to `app.use(...)` or
`router.use(...)`. Execution happens directly inside `sadeh-core` (Rust)
without crossing into Python on each request.
"""

from __future__ import annotations

import hmac
import re
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any, Awaitable, Callable, Iterable

from sadeh._native import load_native

if TYPE_CHECKING:
    from sadeh._core import Request, Response

_SIZE_PATTERN = re.compile(r"^\s*(\d+(?:\.\d+)?)\s*(b|kb|mb|gb|kib|mib|gib)?\s*$", re.IGNORECASE)
_SIZE_UNITS = {
    None: 1,
    "b": 1,
    "kb": 1000,
    "mb": 1000 * 1000,
    "gb": 1000 * 1000 * 1000,
    "kib": 1024,
    "mib": 1024 * 1024,
    "gib": 1024 * 1024 * 1024,
}
_DURATION_PATTERN = re.compile(r"^\s*(\d+(?:\.\d+)?)\s*(ms|s|m|h|d)?\s*$", re.IGNORECASE)
_DURATION_UNITS = {
    None: 1.0,
    "ms": 0.001,
    "s": 1.0,
    "m": 60.0,
    "h": 3600.0,
    "d": 86400.0,
}


def parse_duration(value: int | float | str, field: str = "window") -> float:
    """Parse seconds from a positive number or string such as `'1m'`, `'15s'`, `'1h'`, `'7d'`."""
    if isinstance(value, bool):
        raise ValueError(f"{field} must be a positive number or duration string (got {value!r})")
    if isinstance(value, (int, float)):
        if value <= 0:
            raise ValueError(f"{field} must be greater than 0 (got {value!r})")
        return float(value)
    if isinstance(value, str):
        match = _DURATION_PATTERN.match(value)
        if not match:
            raise ValueError(f"invalid duration string for {field}: {value!r}")
        num = float(match.group(1))
        unit = match.group(2).lower() if match.group(2) else None
        total = num * _DURATION_UNITS[unit]
        if total <= 0:
            raise ValueError(f"{field} must be greater than 0 (got {value!r})")
        return total
    raise TypeError(f"{field} must be a number or duration string (got {type(value).__name__})")


def parse_size(value: int | str, field: str = "limit") -> int:
    """Parse a byte count from an int or human-readable size string (e.g. `'10MB'`)."""
    if isinstance(value, bool):
        raise ValueError(f"{field} must be a positive int or size string (got {value!r})")
    if isinstance(value, int):
        if value <= 0:
            raise ValueError(f"{field} must be greater than 0 (got {value!r})")
        return value
    if isinstance(value, str):
        match = _SIZE_PATTERN.match(value)
        if not match:
            raise ValueError(f"invalid size string for {field}: {value!r}")
        num = float(match.group(1))
        unit = match.group(2).lower() if match.group(2) else None
        total = int(num * _SIZE_UNITS[unit])
        if total <= 0:
            raise ValueError(f"{field} must be greater than 0 (got {value!r})")
        return total
    raise TypeError(f"{field} must be an int or size string (got {type(value).__name__})")


@dataclass(frozen=True, slots=True)
class NativeMiddleware:
    """Descriptor for middleware implemented directly inside `sadeh-core`."""

    kind: str
    options: dict[str, Any]


def _normalize_str_list(value: str | Iterable[str], field: str) -> list[str]:
    if isinstance(value, str):
        return [value]
    items = list(value)
    if not all(isinstance(x, str) for x in items):
        raise TypeError(f"{field} entries must be strings")
    return items


def cors(
    *,
    origins: str | Iterable[str] = "*",
    methods: Iterable[str] | None = None,
    allowed_headers: str | Iterable[str] = "*",
    expose_headers: Iterable[str] | None = None,
    allow_credentials: bool = False,
    max_age: int | None = 600,
) -> NativeMiddleware:
    """Configure Rust-native CORS headers and `OPTIONS` preflight handling."""
    origin_list = _normalize_str_list(origins, "origins")
    if not origin_list:
        raise ValueError("CORS origins must not be empty")
    if allow_credentials and "*" in origin_list:
        raise ValueError(
            "CORS allow_credentials=True cannot be combined with wildcard origin '*'; "
            "specify explicit origins"
        )
    if max_age is not None and (isinstance(max_age, bool) or max_age < 0):
        raise ValueError(f"CORS max_age must be a non-negative int or None (got {max_age!r})")

    opts: dict[str, Any] = {
        "origins": origin_list,
        "allowed_headers": _normalize_str_list(allowed_headers, "allowed_headers"),
        "allow_credentials": bool(allow_credentials),
        "max_age": max_age,
    }
    if methods is not None:
        opts["methods"] = _normalize_str_list(methods, "methods")
    if expose_headers is not None:
        opts["expose_headers"] = _normalize_str_list(expose_headers, "expose_headers")
    return NativeMiddleware(kind="cors", options=opts)


def json_parser(
    *,
    limit: int | str = "10MB",
    strict: bool = False,
) -> NativeMiddleware:
    """Parse `application/json` request bodies in Rust before invoking Python."""
    return NativeMiddleware(
        kind="json_parser",
        options={
            "limit": parse_size(limit, "limit"),
            "strict": bool(strict),
        },
    )


def urlencoded(
    *,
    limit: int | str = "1MB",
    max_fields: int = 1000,
) -> NativeMiddleware:
    """Parse `application/x-www-form-urlencoded` request bodies in Rust."""
    if isinstance(max_fields, bool) or not isinstance(max_fields, int) or max_fields <= 0:
        raise ValueError(f"max_fields must be a positive int (got {max_fields!r})")
    return NativeMiddleware(
        kind="urlencoded",
        options={
            "limit": parse_size(limit, "limit"),
            "max_fields": max_fields,
        },
    )


def logger(
    *,
    format: str = "dev",
    skip_paths: Iterable[str] | None = None,
) -> NativeMiddleware:
    """Emit request/response logs directly from Rust (`'dev'`, `'tiny'`, or `'json'`)."""
    fmt = format.lower()
    if fmt not in {"dev", "tiny", "json"}:
        raise ValueError(
            f"unsupported logger format {format!r} (expected 'dev', 'tiny', or 'json')"
        )
    opts: dict[str, Any] = {"format": fmt}
    if skip_paths is not None:
        opts["skip_paths"] = _normalize_str_list(skip_paths, "skip_paths")
    return NativeMiddleware(kind="logger", options=opts)


def security_headers(
    *,
    content_type_options: bool = True,
    frame_options: str | None = "DENY",
    referrer_policy: str | None = "strict-origin-when-cross-origin",
    dns_prefetch_control: str | None = "off",
    content_security_policy: str | None = "default-src 'self'",
    permissions_policy: str | None = "camera=(), microphone=(), geolocation=()",
    hsts_max_age: int | None = None,
    hsts_include_subdomains: bool = True,
) -> NativeMiddleware:
    """Apply Helmet-style secure HTTP headers in Rust on every response."""
    return NativeMiddleware(
        kind="security_headers",
        options={
            "content_type_options": bool(content_type_options),
            "frame_options": frame_options,
            "referrer_policy": referrer_policy,
            "dns_prefetch_control": dns_prefetch_control,
            "content_security_policy": content_security_policy,
            "permissions_policy": permissions_policy,
            "hsts_max_age": hsts_max_age,
            "hsts_include_subdomains": bool(hsts_include_subdomains),
        },
    )


def rate_limit(
    *,
    max_requests: int = 100,
    window: int | float | str = "1m",
    key_header: str | None = None,
    max_tracked_keys: int = 50_000,
    message: str = "Too Many Requests",
) -> NativeMiddleware:
    """Rust-native fixed-window rate limiter with bounded memory and `429` + `Retry-After`."""
    if isinstance(max_requests, bool) or not isinstance(max_requests, int) or max_requests <= 0:
        raise ValueError(f"max_requests must be a positive int (got {max_requests!r})")
    window_secs = parse_duration(window, "window")
    return NativeMiddleware(
        kind="rate_limit",
        options={
            "max_requests": max_requests,
            "window_secs": window_secs,
            "key_header": key_header,
            "max_tracked_keys": int(max_tracked_keys),
            "message": message,
        },
    )


def compress(
    *,
    min_size: int | str = "1KB",
    level: int = 6,
    gzip: bool = True,
    brotli: bool = True,
    brotli_quality: int = 4,
) -> NativeMiddleware:
    """Rust-native Brotli & gzip response compression (leaves streaming file/channel bodies intact)."""
    if isinstance(level, bool) or not isinstance(level, int) or not (0 <= level <= 9):
        raise ValueError(f"compression level must be 0..=9 (got {level!r})")
    if (
        isinstance(brotli_quality, bool)
        or not isinstance(brotli_quality, int)
        or not (0 <= brotli_quality <= 11)
    ):
        raise ValueError(f"brotli_quality must be 0..=11 (got {brotli_quality!r})")
    return NativeMiddleware(
        kind="compress",
        options={
            "min_size": parse_size(min_size, "min_size"),
            "level": level,
            "enable_gzip": bool(gzip),
            "enable_brotli": bool(brotli),
            "brotli_quality": brotli_quality,
        },
    )


def ip_filter(
    *,
    allow: Iterable[str] | None = None,
    deny: Iterable[str] | None = None,
) -> NativeMiddleware:
    """Rust-native IP allowlist/denylist middleware supporting IPv4/IPv6 CIDR."""
    return NativeMiddleware(
        kind="ip_filter",
        options={
            "allow": _normalize_str_list(allow, "allow") if allow is not None else [],
            "deny": _normalize_str_list(deny, "deny") if deny is not None else [],
        },
    )


def body_limit(limit: int | str) -> NativeMiddleware:
    """Rust-native per-route/prefix request body size limit (`413 Payload Too Large`)."""
    return NativeMiddleware(
        kind="body_limit",
        options={"limit": parse_size(limit, "limit")},
    )


def csrf(
    *,
    cookie_name: str = "sadeh_csrf",
    header_name: str = "X-CSRF-Token",
    secure: bool = True,
    same_site: str = "Lax",
) -> Callable[[Request, Response, Callable[[], Awaitable[Any]]], Awaitable[Any]]:
    """Double-submit cookie CSRF protection middleware for state-changing requests.

    Sets a CSPRNG CSRF cookie on safe requests (`GET`/`HEAD`/`OPTIONS`) if absent,
    and requires unsafe requests (`POST`/`PUT`/`PATCH`/`DELETE`) to echo the matching
    token in `header_name` (or `_csrf` form/JSON body field) using constant-time comparison.
    """
    safe_methods = frozenset({"GET", "HEAD", "OPTIONS"})

    async def _csrf_middleware(req, res, next):
        cookie_token = req.cookies.get(cookie_name)
        if req.method in safe_methods:
            if not cookie_token:
                new_token = load_native().random_token_hex(32)
                res.cookie(
                    cookie_name,
                    new_token,
                    secure=secure,
                    http_only=False,  # Readable by frontend JS to echo in X-CSRF-Token
                    same_site=same_site,
                )
            await next()
            return

        provided = req.get(header_name)
        if not provided and isinstance(req.body, dict):
            raw_field = req.body.get("_csrf")
            if isinstance(raw_field, str):
                provided = raw_field

        if (
            not cookie_token
            or not provided
            or not hmac.compare_digest(cookie_token.encode("utf-8"), provided.encode("utf-8"))
        ):
            return res.status(403).json({"error": "Invalid or missing CSRF token"})
        await next()

    return _csrf_middleware


__all__ = [
    "NativeMiddleware",
    "cors",
    "json_parser",
    "urlencoded",
    "logger",
    "security_headers",
    "rate_limit",
    "compress",
    "ip_filter",
    "body_limit",
    "csrf",
    "parse_size",
    "parse_duration",
]
