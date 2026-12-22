"""Sadeh exception hierarchy."""

from __future__ import annotations


class SadehError(Exception):
    """Base error for Sadeh configuration and routing failures."""


class InvalidRouteError(SadehError, ValueError):
    """Raised when a route path, HTTP method, or handler is invalid."""


class NativeExtensionNotBuiltError(SadehError, ImportError):
    """Raised when the compiled Rust core (`sadeh._core`) is unavailable."""


try:
    from sadeh._core import ResponseAlreadySentError
except ImportError:
    class ResponseAlreadySentError(RuntimeError):  # type: ignore[no-redef]
        """Raised when code attempts to modify or send an already-sent response."""
