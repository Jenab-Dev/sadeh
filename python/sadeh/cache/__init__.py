"""Thread-safe in-memory TTL cache with bounded capacity and optional backend protocol.

Note: `Cache` stores entries in process memory and does not persist across restarts
or share state across multiple worker processes. Implement `CacheBackend` for Redis
or other external stores.
"""

from __future__ import annotations

import threading
import time
from typing import Any, Callable, Protocol


class CacheBackend(Protocol):
    """Optional external cache adapter protocol (e.g. Redis)."""

    def get(self, key: str, default: Any = None) -> Any: ...
    def set(self, key: str, value: Any, ttl: float | None = None) -> None: ...
    def delete(self, key: str) -> bool: ...
    def clear(self) -> None: ...


class Cache:
    """In-memory TTL cache with automatic expiration and bounded eviction."""

    def __init__(self, ttl: float | None = 300.0, max_size: int = 10_000) -> None:
        if ttl is not None and (isinstance(ttl, bool) or ttl <= 0):
            raise ValueError(f"ttl must be positive or None (got {ttl!r})")
        if isinstance(max_size, bool) or not isinstance(max_size, int) or max_size <= 0:
            raise ValueError(f"max_size must be a positive int (got {max_size!r})")
        self.default_ttl = float(ttl) if ttl is not None else None
        self.max_size = max_size
        self._lock = threading.RLock()
        self._entries: dict[str, tuple[Any, float | None]] = {}

    def _evict_expired(self, now: float) -> None:
        expired = [k for k, (_, exp) in self._entries.items() if exp is not None and now >= exp]
        for key in expired:
            self._entries.pop(key, None)

    def set(self, key: str, value: Any, ttl: float | None = None) -> None:
        effective_ttl = self.default_ttl if ttl is None else float(ttl)
        if effective_ttl is not None and effective_ttl <= 0:
            self.delete(key)
            return
        now = time.monotonic()
        expires_at = now + effective_ttl if effective_ttl is not None else None
        with self._lock:
            if len(self._entries) >= self.max_size and key not in self._entries:
                self._evict_expired(now)
                if len(self._entries) >= self.max_size:
                    # Evict oldest inserted entry (dict preserves insertion order).
                    oldest_key = next(iter(self._entries))
                    self._entries.pop(oldest_key, None)
            self._entries.pop(key, None)
            self._entries[key] = (value, expires_at)

    def get(self, key: str, default: Any = None) -> Any:
        now = time.monotonic()
        with self._lock:
            entry = self._entries.get(key)
            if entry is None:
                return default
            value, expires_at = entry
            if expires_at is not None and now >= expires_at:
                self._entries.pop(key, None)
                return default
            return value

    def has(self, key: str) -> bool:
        sentinel = object()
        return self.get(key, sentinel) is not sentinel

    def delete(self, key: str) -> bool:
        with self._lock:
            return self._entries.pop(key, None) is not None

    def invalidate_prefix(self, prefix: str) -> int:
        with self._lock:
            keys = [k for k in self._entries if k.startswith(prefix)]
            for key in keys:
                self._entries.pop(key, None)
            return len(keys)

    def get_or_set(
        self,
        key: str,
        factory: Callable[[], Any],
        ttl: float | None = None,
    ) -> Any:
        sentinel = object()
        cached = self.get(key, sentinel)
        if cached is not sentinel:
            return cached
        value = factory()
        self.set(key, value, ttl=ttl)
        return value

    def clear(self) -> None:
        with self._lock:
            self._entries.clear()

    def __len__(self) -> int:
        now = time.monotonic()
        with self._lock:
            self._evict_expired(now)
            return len(self._entries)


__all__ = ["Cache", "CacheBackend"]
