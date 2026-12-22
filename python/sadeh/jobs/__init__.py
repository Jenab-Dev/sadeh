"""In-process background job runner for Sadeh (no decorators required).

IMPORTANT — DURABILITY NOTICE:
The built-in `InMemoryJobRunner` executes tasks in-process inside memory.
Jobs queued here DO NOT survive application crashes or process restarts.
For durable production queues that survive restarts, implement `JobQueueBackend`
against a persistent broker such as Redis, PostgreSQL, or RabbitMQ.

Example (no decorators):
    from sadeh.jobs import task

    async def send_email_fn(email):
        print("Sending email", email)

    send_email = task(send_email_fn, retries=3, retry_delay=0.5)
    job = await send_email.delay("user@example.com")
"""

from __future__ import annotations

import asyncio
import inspect
import uuid
from dataclasses import dataclass, field
from typing import Any, Callable, Protocol


class JobQueueBackend(Protocol):
    """Protocol for durable external job queues (Redis, Postgres, RabbitMQ, etc.)."""

    async def enqueue(
        self,
        name: str,
        args: tuple[Any, ...],
        kwargs: dict[str, Any],
        *,
        delay: float = 0.0,
        queue: str = "default",
    ) -> str: ...


@dataclass
class JobRecord:
    """Live status handle for an in-process background job."""

    id: str
    name: str
    queue: str
    status: str = "queued"  # queued | running | completed | failed
    attempts: int = 0
    max_retries: int = 0
    result: Any = None
    error: str | None = None
    _done: asyncio.Event = field(default_factory=asyncio.Event, repr=False)

    async def wait(self, timeout: float | None = None) -> JobRecord:
        await asyncio.wait_for(self._done.wait(), timeout=timeout)
        return self


class InMemoryJobRunner:
    """Non-durable in-process async job runner supporting queues, delays, and retries."""

    def __init__(self, concurrency: int = 4) -> None:
        if concurrency <= 0:
            raise ValueError("concurrency must be positive")
        self.concurrency = concurrency
        self._sem = asyncio.Semaphore(concurrency)
        self._tasks: set[asyncio.Task[None]] = set()
        self.jobs: dict[str, JobRecord] = {}

    def submit(
        self,
        fn: Callable[..., Any],
        args: tuple[Any, ...],
        kwargs: dict[str, Any],
        *,
        name: str | None = None,
        queue: str = "default",
        delay: float = 0.0,
        retries: int = 0,
        retry_delay: float = 0.5,
        max_backoff: float = 30.0,
        on_failure: Callable[[JobRecord, BaseException], Any] | None = None,
    ) -> JobRecord:
        if delay < 0:
            raise ValueError("delay must be non-negative")
        if retries < 0:
            raise ValueError("retries must be non-negative")

        job = JobRecord(
            id=uuid.uuid4().hex,
            name=name or getattr(fn, "__name__", "job"),
            queue=queue,
            max_retries=retries,
        )
        self.jobs[job.id] = job
        bg = asyncio.create_task(
            self._run_job(job, fn, args, kwargs, delay, retry_delay, max_backoff, on_failure)
        )
        self._tasks.add(bg)
        bg.add_done_callback(self._tasks.discard)
        return job

    async def _run_job(
        self,
        job: JobRecord,
        fn: Callable[..., Any],
        args: tuple[Any, ...],
        kwargs: dict[str, Any],
        delay: float,
        retry_delay: float,
        max_backoff: float,
        on_failure: Callable[[JobRecord, BaseException], Any] | None,
    ) -> None:
        if delay > 0:
            await asyncio.sleep(delay)

        async with self._sem:
            last_exc: BaseException | None = None
            for attempt in range(job.max_retries + 1):
                job.attempts = attempt + 1
                job.status = "running"
                try:
                    if inspect.iscoroutinefunction(fn):
                        job.result = await fn(*args, **kwargs)
                    else:
                        job.result = await asyncio.to_thread(fn, *args, **kwargs)
                    job.status = "completed"
                    job.error = None
                    job._done.set()
                    return
                except Exception as exc:
                    last_exc = exc
                    job.error = f"{type(exc).__name__}: {exc}"
                    if attempt < job.max_retries:
                        backoff = min(retry_delay * (2**attempt), max_backoff)
                        if backoff > 0:
                            await asyncio.sleep(backoff)

            job.status = "failed"
            if on_failure is not None and last_exc is not None:
                try:
                    if inspect.iscoroutinefunction(on_failure):
                        await on_failure(job, last_exc)
                    else:
                        on_failure(job, last_exc)
                except Exception:
                    pass
            job._done.set()

    async def drain(self, timeout: float | None = None) -> None:
        """Wait for all currently scheduled in-process jobs to finish."""
        pending = list(self._tasks)
        if not pending:
            return
        await asyncio.wait_for(asyncio.gather(*pending, return_exceptions=True), timeout=timeout)

    def clear_history(self) -> None:
        """Drop finished job records to bound memory in long-running processes."""
        finished = [jid for jid, rec in self.jobs.items() if rec.status in {"completed", "failed"}]
        for jid in finished:
            self.jobs.pop(jid, None)


_default_runner: InMemoryJobRunner | None = None


def get_default_runner() -> InMemoryJobRunner:
    global _default_runner
    if _default_runner is None:
        _default_runner = InMemoryJobRunner()
    return _default_runner


class BackgroundTask:
    """Wrapper returned by `task(fn, ...)` exposing `.delay(...)`."""

    def __init__(
        self,
        fn: Callable[..., Any],
        *,
        name: str | None = None,
        queue: str = "default",
        retries: int = 0,
        retry_delay: float = 0.5,
        max_backoff: float = 30.0,
        on_failure: Callable[[JobRecord, BaseException], Any] | None = None,
        runner: InMemoryJobRunner | None = None,
    ) -> None:
        if not callable(fn):
            raise TypeError("task() expects a callable")
        self.fn = fn
        self.name = name or getattr(fn, "__name__", "task")
        self.queue = queue
        self.retries = retries
        self.retry_delay = retry_delay
        self.max_backoff = max_backoff
        self.on_failure = on_failure
        self._runner = runner

    def __call__(self, *args: Any, **kwargs: Any) -> Any:
        return self.fn(*args, **kwargs)

    async def delay(self, *args: Any, delay: float = 0.0, **kwargs: Any) -> JobRecord:
        """Schedule the task in-process on the active event loop (non-durable)."""
        runner = self._runner if self._runner is not None else get_default_runner()
        return runner.submit(
            self.fn,
            args,
            kwargs,
            name=self.name,
            queue=self.queue,
            delay=delay,
            retries=self.retries,
            retry_delay=self.retry_delay,
            max_backoff=self.max_backoff,
            on_failure=self.on_failure,
        )


def task(
    fn: Callable[..., Any],
    *,
    name: str | None = None,
    queue: str = "default",
    retries: int = 0,
    retry_delay: float = 0.5,
    max_backoff: float = 30.0,
    on_failure: Callable[[JobRecord, BaseException], Any] | None = None,
    runner: InMemoryJobRunner | None = None,
) -> BackgroundTask:
    """Create a background task without decorators: `send_email = task(send_email_fn)`."""
    return BackgroundTask(
        fn,
        name=name,
        queue=queue,
        retries=retries,
        retry_delay=retry_delay,
        max_backoff=max_backoff,
        on_failure=on_failure,
        runner=runner,
    )


__all__ = [
    "task",
    "BackgroundTask",
    "InMemoryJobRunner",
    "JobRecord",
    "JobQueueBackend",
    "get_default_runner",
]
