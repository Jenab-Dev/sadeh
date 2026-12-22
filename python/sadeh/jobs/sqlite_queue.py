"""Durable single-node SQLite WAL job queue (stdlib only, zero external deps).

Survives process restarts and crashes via SQLite WAL mode, atomic `BEGIN IMMEDIATE`
claiming, lease expiration recovery, exponential retry scheduling, and JSON payloads
(never `pickle`).
"""

from __future__ import annotations

import asyncio
import json
import sqlite3
import threading
import time
import uuid
from pathlib import Path
from typing import Any


class SQLiteJobQueue:
    """Persistent single-node job queue conforming to `JobQueueBackend`."""

    def __init__(self, path: str | Path = "sadeh_jobs.db") -> None:
        self.path = str(path)
        self._lock = threading.RLock()
        self._conn = sqlite3.connect(self.path, check_same_thread=False, isolation_level=None)
        self._conn.row_factory = sqlite3.Row
        with self._lock:
            self._conn.execute("PRAGMA journal_mode=WAL")
            self._conn.execute("PRAGMA synchronous=NORMAL")
            self._conn.execute("PRAGMA busy_timeout=5000")
            self._conn.execute(
                """
                CREATE TABLE IF NOT EXISTS sadeh_jobs (
                    id TEXT PRIMARY KEY,
                    queue TEXT NOT NULL,
                    name TEXT NOT NULL,
                    payload_json TEXT NOT NULL,
                    status TEXT NOT NULL,
                    attempts INTEGER NOT NULL DEFAULT 0,
                    max_retries INTEGER NOT NULL DEFAULT 3,
                    run_at REAL NOT NULL,
                    lease_until REAL,
                    last_error TEXT,
                    created_at REAL NOT NULL,
                    updated_at REAL NOT NULL
                )
                """
            )
            self._conn.execute(
                """
                CREATE INDEX IF NOT EXISTS idx_sadeh_jobs_ready
                ON sadeh_jobs (queue, status, run_at)
                """
            )

    def enqueue_sync(
        self,
        name: str,
        args: tuple[Any, ...] = (),
        kwargs: dict[str, Any] | None = None,
        *,
        delay: float = 0.0,
        queue: str = "default",
        max_retries: int = 3,
    ) -> str:
        if delay < 0:
            raise ValueError("delay must be non-negative")
        if max_retries < 0:
            raise ValueError("max_retries must be non-negative")
        now = time.time()
        job_id = uuid.uuid4().hex
        payload = json.dumps(
            {"args": list(args), "kwargs": dict(kwargs or {})},
            separators=(",", ":"),
        )
        with self._lock:
            self._conn.execute(
                """
                INSERT INTO sadeh_jobs
                    (id, queue, name, payload_json, status, attempts, max_retries, run_at, created_at, updated_at)
                VALUES (?, ?, ?, ?, 'queued', 0, ?, ?, ?, ?)
                """,
                (job_id, queue, name, payload, max_retries, now + delay, now, now),
            )
        return job_id

    async def enqueue(
        self,
        name: str,
        args: tuple[Any, ...],
        kwargs: dict[str, Any],
        *,
        delay: float = 0.0,
        queue: str = "default",
        max_retries: int = 3,
    ) -> str:
        return await asyncio.to_thread(
            self.enqueue_sync,
            name,
            args,
            kwargs,
            delay=delay,
            queue=queue,
            max_retries=max_retries,
        )

    def claim_sync(
        self,
        *,
        queue: str = "default",
        lease_seconds: float = 60.0,
    ) -> dict[str, Any] | None:
        """Atomically claim the next ready job (including expired crashed leases)."""
        now = time.time()
        lease_until = now + max(1.0, lease_seconds)
        with self._lock:
            self._conn.execute("BEGIN IMMEDIATE")
            try:
                row = self._conn.execute(
                    """
                    SELECT * FROM sadeh_jobs
                    WHERE queue = ?
                      AND (
                          (status = 'queued' AND run_at <= ?)
                          OR (status = 'running' AND lease_until IS NOT NULL AND lease_until <= ?)
                      )
                    ORDER BY run_at ASC, created_at ASC
                    LIMIT 1
                    """,
                    (queue, now, now),
                ).fetchone()
                if row is None:
                    self._conn.execute("COMMIT")
                    return None
                new_attempts = int(row["attempts"]) + 1
                self._conn.execute(
                    """
                    UPDATE sadeh_jobs
                    SET status = 'running', attempts = ?, lease_until = ?, updated_at = ?
                    WHERE id = ?
                    """,
                    (new_attempts, lease_until, now, row["id"]),
                )
                self._conn.execute("COMMIT")
                payload = json.loads(row["payload_json"])
                return {
                    "id": row["id"],
                    "queue": row["queue"],
                    "name": row["name"],
                    "args": payload.get("args", []),
                    "kwargs": payload.get("kwargs", {}),
                    "status": "running",
                    "attempts": new_attempts,
                    "max_retries": int(row["max_retries"]),
                    "last_error": row["last_error"],
                }
            except Exception:
                self._conn.execute("ROLLBACK")
                raise

    async def claim(
        self,
        *,
        queue: str = "default",
        lease_seconds: float = 60.0,
    ) -> dict[str, Any] | None:
        return await asyncio.to_thread(
            self.claim_sync,
            queue=queue,
            lease_seconds=lease_seconds,
        )

    def ack_sync(self, job_id: str) -> bool:
        now = time.time()
        with self._lock:
            cur = self._conn.execute(
                """
                UPDATE sadeh_jobs
                SET status = 'completed', lease_until = NULL, updated_at = ?
                WHERE id = ? AND status = 'running'
                """,
                (now, job_id),
            )
            return cur.rowcount > 0

    async def ack(self, job_id: str) -> bool:
        return await asyncio.to_thread(self.ack_sync, job_id)

    def retry_sync(
        self,
        job_id: str,
        *,
        error: str = "",
        backoff_seconds: float = 1.0,
    ) -> str:
        """Requeue a job with backoff, or mark permanently `failed` when retries are exhausted."""
        now = time.time()
        with self._lock:
            row = self._conn.execute(
                "SELECT attempts, max_retries FROM sadeh_jobs WHERE id = ?",
                (job_id,),
            ).fetchone()
            if row is None:
                return "missing"
            if int(row["attempts"]) > int(row["max_retries"]):
                self._conn.execute(
                    """
                    UPDATE sadeh_jobs
                    SET status = 'failed', lease_until = NULL, last_error = ?, updated_at = ?
                    WHERE id = ?
                    """,
                    (error, now, job_id),
                )
                return "failed"
            self._conn.execute(
                """
                UPDATE sadeh_jobs
                SET status = 'queued', run_at = ?, lease_until = NULL, last_error = ?, updated_at = ?
                WHERE id = ?
                """,
                (now + max(0.0, backoff_seconds), error, now, job_id),
            )
            return "queued"

    async def retry(
        self,
        job_id: str,
        *,
        error: str = "",
        backoff_seconds: float = 1.0,
    ) -> str:
        return await asyncio.to_thread(
            self.retry_sync,
            job_id,
            error=error,
            backoff_seconds=backoff_seconds,
        )

    def fail_sync(self, job_id: str, *, error: str = "") -> bool:
        now = time.time()
        with self._lock:
            cur = self._conn.execute(
                """
                UPDATE sadeh_jobs
                SET status = 'failed', lease_until = NULL, last_error = ?, updated_at = ?
                WHERE id = ?
                """,
                (error, now, job_id),
            )
            return cur.rowcount > 0

    async def fail(self, job_id: str, *, error: str = "") -> bool:
        return await asyncio.to_thread(self.fail_sync, job_id, error=error)

    def get(self, job_id: str) -> dict[str, Any] | None:
        with self._lock:
            row = self._conn.execute(
                "SELECT * FROM sadeh_jobs WHERE id = ?",
                (job_id,),
            ).fetchone()
        if row is None:
            return None
        payload = json.loads(row["payload_json"])
        return {
            "id": row["id"],
            "queue": row["queue"],
            "name": row["name"],
            "args": payload.get("args", []),
            "kwargs": payload.get("kwargs", {}),
            "status": row["status"],
            "attempts": int(row["attempts"]),
            "max_retries": int(row["max_retries"]),
            "run_at": float(row["run_at"]),
            "lease_until": row["lease_until"],
            "last_error": row["last_error"],
        }

    def stats(self, queue: str = "default") -> dict[str, int]:
        counts = {"queued": 0, "running": 0, "completed": 0, "failed": 0}
        with self._lock:
            rows = self._conn.execute(
                "SELECT status, COUNT(*) AS cnt FROM sadeh_jobs WHERE queue = ? GROUP BY status",
                (queue,),
            ).fetchall()
        for row in rows:
            counts[str(row["status"])] = int(row["cnt"])
        return counts

    def close(self) -> None:
        with self._lock:
            self._conn.close()


__all__ = ["SQLiteJobQueue"]
