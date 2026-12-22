"""Signed cookie helpers backed by Rust HMAC-SHA256 (constant-time verification)."""

from __future__ import annotations

from sadeh._native import load_native


def sign_cookie(value: str, secret: str) -> str:
    """Sign a cookie value using Rust HMAC-SHA256 (`s:<value>.<mac>`)."""
    if not secret:
        raise ValueError("cookie signing secret must not be empty")
    return load_native().sign_value(value, secret)


def unsign_cookie(signed: str, secret: str) -> str | None:
    """Verify and unwrap a signed cookie value, returning `None` if tampered."""
    if not secret:
        raise ValueError("cookie signing secret must not be empty")
    return load_native().unsign_value(signed, secret)


__all__ = ["sign_cookie", "unsign_cookie"]
