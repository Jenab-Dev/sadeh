# Deployment & Operations

## Recommended Production Topology

Run Sadeh behind a TLS-terminating reverse proxy (Nginx, Caddy, Envoy, or a cloud load balancer) speaking HTTP/1.1 or HTTP/2 to Sadeh worker processes:

```text
Internet (HTTPS / WSS)
   │
Reverse Proxy (TLS, HSTS, slow-client buffering, load balancing)
   │
Sadeh Workers (bind 127.0.0.1:3001..300N or container port 3000)
```

## Reverse Proxy & Keep-Alive Tuning

- **`header_read_timeout`:** Hyper applies `header_read_timeout` to both initial header reads and idle keep-alive sockets. Set your reverse proxy's upstream idle keep-alive timeout slightly **lower** than Sadeh's `header_read_timeout` (e.g., proxy `5s`, Sadeh `10s`) to prevent race-condition resets.
- **`trust_proxy` & rate limiting:** When running behind a trusted proxy, set `key_header="X-Forwarded-For"` on `rate_limit(...)` only if the proxy overwrites/sanitizes `X-Forwarded-For` from untrusted clients.
- **Health & Metrics:** Enable `app.enable_metrics("/metrics")` (served purely from Rust) and restrict `/metrics` to internal monitoring networks (e.g. via `ip_filter` or reverse-proxy rules).

## Graceful Shutdown

`app.listen(...)` traps `SIGINT` (and `SIGTERM` on Unix), stops accepting new connections, signals Hyper's `GracefulShutdown` to finish in-flight requests up to `shutdown_timeout` (default `10s`), shuts down the Python `asyncio` event loop thread, and runs registered `app.on_shutdown(...)` hooks.

## Multi-Core Scaling

Python route handlers share one interpreter GIL per process. To scale across multiple CPU cores:
- Run multiple independent Sadeh processes (one per vCPU or container replica) behind your reverse proxy/orchestrator.
- Back shared sessions, cache, rate limits, and durable background jobs with external services (Redis, PostgreSQL, RabbitMQ) rather than in-process memory.
- Keep `max_body_bytes` and `upload(..., max_size=...)` bounded and mount persistent `uploads/` storage (or implement `StorageAdapter` for S3-compatible object storage).

## Performance Checklist

- Always build/install with `--release` (`maturin develop --release` or prebuilt PyPI wheels).
- Prefer Rust-native middleware (`cors`, `json_parser`, `urlencoded`, `logger`, `security_headers`, `rate_limit`, `compress`, `ip_filter`, `body_limit`, `static`) over equivalent Python middleware.
- Use `upload(...)` + `await file.save(...)` for large uploads and `res.send_file(...)` / `static(...)` for downloads — both stream directly through Rust without loading whole files into Python RAM.
- Use pure-sync handlers on pure-CPU/in-memory routes with zero `await` calls to stay on Sadeh's fastest `spawn_blocking` fast path; use `async def` for concurrent I/O and WebSockets.
