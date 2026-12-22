"""Optional Redis-backed cache, session store, and job queue adapters.

Uses JSON serialization exclusively (never `pickle`) and requires the optional
`redis` package (`pip install sadeh[redis]`), or pass a preconfigured `client`.
"""

from __future__ import annotations

import asyncio
import json
import time
import uuid
from typing import Any


def _load_redis_client(url: str | None, client: Any) -> Any:
    if client is not None:
        return client
    try:
        import redis  # type: ignore[import-not-found]
    except ImportError as exc:
        raise ImportError(
            "Redis adapters require optional dependency 'redis'. "
            "Install it with: pip install sadeh[redis]"
        ) from exc
    return redis.Redis.from_url(url or "redis://127.0.0.1:6379/0", decode_responses=True)


class RedisCache:
    """JSON-serialized Redis adapter conforming to `CacheBackend`."""

    def __init__(
        self,
        url: str | None = None,
        *,
        prefix: str = "sadeh:cache:",
        default_ttl: float | None = 300.0,
        client: Any = None,
    ) -> None:
        self.prefix = prefix
        self.default_ttl = default_ttl
        self._client = _load_redis_client(url, client)

    def _key(self, key: str) -> str:
        return f"{self.prefix}{key}"

    def get(self, key: str, default: Any = None) -> Any:
        raw = self._client.get(self._key(key))
        if raw is None:
            return default
        if isinstance(raw, bytes):
            raw = raw.decode("utf-8")
        return json.loads(raw)

    def set(self, key: str, value: Any, ttl: float | None = None) -> None:
        encoded = json.dumps(value, separators=(",", ":"))
        effective_ttl = self.default_ttl if ttl is None else ttl
        if effective_ttl is None:
            self._client.set(self._key(key), encoded)
        else:
            secs = max(1, int(round(effective_ttl)))
            self._client.setex(self._key(key), secs, encoded)

    def delete(self, key: str) -> bool:
        return bool(self._client.delete(self._key(key)))

    def clear(self) -> None:
        """Delete only keys under `self.prefix` using `SCAN` (never `FLUSHDB`)."""
        pattern = f"{self.prefix}*"
        cursor = 0
        while True:
            cursor, keys = self._client.scan(cursor=cursor, match=pattern, count=200)
            if keys:
                self._client.delete(*keys)
            if cursor == 0:
                break


class RedisSessionStore:
    """JSON-serialized Redis session store conforming to `SessionStore`."""

    def __init__(
        self,
        url: str | None = None,
        *,
        prefix: str = "sadeh:session:",
        client: Any = None,
    ) -> None:
        self.prefix = prefix
        self._client = _load_redis_client(url, client)

    def _key(self, session_id: str) -> str:
        return f"{self.prefix}{session_id}"

    def get(self, session_id: str) -> dict[str, Any] | None:
        raw = self._client.get(self._key(session_id))
        if raw is None:
            return None
        if isinstance(raw, bytes):
            raw = raw.decode("utf-8")
        data = json.loads(raw)
        return data if isinstance(data, dict) else None

    def set(self, session_id: str, data: dict[str, Any], ttl_secs: float) -> None:
        secs = max(1, int(round(ttl_secs)))
        self._client.setex(self._key(session_id), secs, json.dumps(data, separators=(",", ":")))

    def delete(self, session_id: str) -> None:
        self._client.delete(self._key(session_id))


class RedisJobQueue:
    """JSON-serialized Redis durable job queue conforming to `JobQueueBackend`."""

    def __init__(
        self,
        url: str | None = None,
        *,
        prefix: str = "sadeh:jobs:",
        client: Any = None,
    ) -> None:
        self.prefix = prefix
        self._client = _load_redis_client(url, client)

    def _ready_key(self, queue: str) -> str:
        return f"{self.prefix}{queue}:ready"

    def _delayed_key(self, queue: str) -> str:
        return f"{self.prefix}{queue}:delayed"

    async def enqueue(
        self,
        name: str,
        args: tuple[Any, ...],
        kwargs: dict[str, Any],
        *,
        delay: float = 0.0,
        queue: str = "default",
    ) -> str:
        if delay < 0:
            raise ValueError("delay must be non-negative")
        job_id = uuid.uuid4().hex
        envelope = json.dumps(
            {
                "id": job_id,
                "name": name,
                "queue": queue,
                "args": list(args),
                "kwargs": dict(kwargs),
                "created_at": time.time(),
            },
            separators=(",", ":"),
        )

        def _push() -> None:
            if delay > 0:
                run_at = time.time() + delay
                self._client.zadd(self._delayed_key(queue), {envelope: run_at})
            else:
                self._client.rpush(self._ready_key(queue), envelope)

        await asyncio.to_thread(_push)
        return job_id

    async def promote_delayed(self, queue: str = "default", *, batch_size: int = 100) -> int:
        now = time.time()

        def _promote() -> int:
            dkey = self._delayed_key(queue)
            rkey = self._ready_key(queue)
            due = self._client.zrangebyscore(dkey, 0, now, start=0, num=batch_size)
            moved = 0
            for raw in due:
                if self._client.zrem(dkey, raw):
                    self._client.rpush(rkey, raw)
                    moved += 1
            return moved

        return await asyncio.to_thread(_promote)

    async def claim(self, queue: str = "default") -> dict[str, Any] | None:
        raw = await asyncio.to_thread(self._client.lpop, self._ready_key(queue))
        if raw is None:
            return None
        if isinstance(raw, bytes):
            raw = raw.decode("utf-8")
        return json.loads(raw)


__all__ = ["RedisCache", "RedisSessionStore", "RedisJobQueue"]
