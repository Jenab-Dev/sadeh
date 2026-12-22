"""Reproducible Phase 1 baseline benchmark for Sadeh (keep-alive HTTP/1.1).

Run inside `.venv`:
    python benchmarks/phase1_baseline.py
"""

from __future__ import annotations

import asyncio
import concurrent.futures
import http.client
import json
import os
import platform
import statistics
import sys
import time

from sadeh import App


def percentile(sorted_values: list[float], pct: float) -> float:
    if not sorted_values:
        return 0.0
    idx = min(len(sorted_values) - 1, int(round((pct / 100.0) * (len(sorted_values) - 1))))
    return sorted_values[idx]


def run_worker(port: int, path: str, requests_per_worker: int) -> tuple[list[float], int]:
    latencies_ms: list[float] = []
    errors = 0
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        for _ in range(requests_per_worker):
            t0 = time.perf_counter()
            try:
                conn.request("GET", path, headers={"Connection": "keep-alive"})
                resp = conn.getresponse()
                resp.read()
                if resp.status != 200:
                    errors += 1
            except OSError:
                errors += 1
                conn.close()
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
            latencies_ms.append((time.perf_counter() - t0) * 1000.0)
    finally:
        conn.close()
    return latencies_ms, errors


def bench_endpoint(
    port: int,
    label: str,
    path: str,
    *,
    workers: int = 8,
    total_requests: int = 8000,
    warmup_requests: int = 400,
) -> dict[str, object]:
    # Warmup
    run_worker(port, path, warmup_requests)

    per_worker = total_requests // workers
    actual_total = per_worker * workers
    t_start = time.perf_counter()
    all_latencies: list[float] = []
    total_errors = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        futures = [pool.submit(run_worker, port, path, per_worker) for _ in range(workers)]
        for fut in concurrent.futures.as_completed(futures):
            lats, errs = fut.result()
            all_latencies.extend(lats)
            total_errors += errs
    elapsed = time.perf_counter() - t_start
    all_latencies.sort()

    rps = actual_total / elapsed if elapsed > 0 else 0.0
    result = {
        "endpoint": label,
        "path": path,
        "workers": workers,
        "requests": actual_total,
        "errors": total_errors,
        "elapsed_s": round(elapsed, 3),
        "rps": round(rps, 1),
        "p50_ms": round(percentile(all_latencies, 50), 3),
        "p95_ms": round(percentile(all_latencies, 95), 3),
        "p99_ms": round(percentile(all_latencies, 99), 3),
        "mean_ms": round(statistics.fmean(all_latencies), 3),
    }
    print(json.dumps(result))
    return result


def main() -> None:
    app = App()

    def sync_json(req, res):
        res.json({"message": "Hello, World!"})

    async def async_json(req, res):
        res.json({"message": "Hello, World!"})

    def param_json(req, res):
        res.json({"id": req.params["id"]})

    async def async_sleep(req, res):
        await asyncio.sleep(0.001)
        res.json({"slept": True})

    app.get("/sync-json", sync_json)
    app.get("/async-json", async_json)
    app.get("/users/:id", param_json)
    app.get("/async-sleep", async_sleep)

    print(
        json.dumps(
            {
                "python": sys.version.split()[0],
                "platform": platform.platform(),
                "cpu_count": os.cpu_count(),
                "machine": platform.machine(),
                "client": "stdlib http.client keep-alive (ThreadPoolExecutor)",
            }
        )
    )

    server = app.start(port=0, host="127.0.0.1")
    try:
        bench_endpoint(server.port, "sync_json", "/sync-json", workers=8, total_requests=8000)
        bench_endpoint(server.port, "async_json", "/async-json", workers=8, total_requests=8000)
        bench_endpoint(server.port, "param_json", "/users/42", workers=8, total_requests=8000)
        bench_endpoint(server.port, "async_sleep_1ms", "/async-sleep", workers=16, total_requests=1600)
    finally:
        server.shutdown()


if __name__ == "__main__":
    main()
