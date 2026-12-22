"""Rust-native static file serving middleware descriptor."""

from __future__ import annotations

from pathlib import Path

from sadeh.middleware import NativeMiddleware


def static(
    root: str | Path,
    *,
    index: str | None = "index.html",
    cache_control: str | None = "public, max-age=3600",
    etag: bool = True,
    last_modified: bool = True,
    dotfiles: str = "deny",
) -> NativeMiddleware:
    """Serve static assets directly from Rust with streaming, ETag, Range, and traversal guards.

    Example:
        from sadeh import App, static
        app.use("/public", static("public/"))
    """
    policy = dotfiles.lower()
    if policy not in {"deny", "ignore", "allow"}:
        raise ValueError(
            f"unsupported dotfiles policy {dotfiles!r} (expected 'deny', 'ignore', or 'allow')"
        )
    return NativeMiddleware(
        kind="static",
        options={
            "root": str(root),
            "index": index,
            "cache_control": cache_control,
            "etag": bool(etag),
            "last_modified": bool(last_modified),
            "dotfiles": policy,
        },
    )
