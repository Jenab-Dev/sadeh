# Phase 4 Verification & Benchmark Results

Real measurements captured on this machine before starting Phase 5 (Advanced Features: WebSockets, Background Jobs, DB integrations, OpenAPI, Metrics, Plugins).

## Features Implemented & Verified

- **Rust-native production middleware** (`crates/sadeh-core/src/middleware/`):
  - `security_headers()` — Helmet-style headers (`X-Content-Type-Options`, `X-Frame-Options`, `Referrer-Policy`, `X-DNS-Prefetch-Control`, `Content-Security-Policy`, `Permissions-Policy`, opt-in `Strict-Transport-Security`).
  - `rate_limit()` — bounded-memory fixed-window limiter with expired-entry eviction, `X-RateLimit-*`, `429 Too Many Requests`, and `Retry-After`.
  - `compress()` — pure-Rust gzip (`flate2`) respecting `Accept-Encoding`, `min_size`, compressible MIME types, and preserving streaming `File`/`Channel` bodies untouched.
  - `ip_filter()` — IPv4/IPv6 exact + CIDR allowlist/denylist (`deny` precedes `allow`).
  - `body_limit()` — per-prefix `PreRoute` (`Content-Length`) and `PostBody` body size limits (`413`).
- **Rust-native cryptography** (`crates/sadeh-core/src/security.rs`):
  - **Argon2id** password hashing & verification (`argon2 0.5`, CSPRNG salt, executed inside `py.detach` so CPU hashing does not stall Python threads).
  - **HS256 JWT** (`hmac 0.12`, `sha2 0.10`, `subtle 2.6` constant-time MAC check, strict `alg == "HS256"` pinning blocking `alg: none` and algorithm confusion, `exp`/`nbf`/`iss`/`aud` validation).
  - **HMAC-SHA256 signed cookies/values** (`s:<value>.<sig>`) and **OS CSPRNG** hex tokens (`getrandom 0.4`).
- **Response cookies** (`res.cookie`, `res.clear_cookie`):
  - Secure defaults (`HttpOnly=True`, `SameSite="Lax"`, `Secure=True`), rejects `SameSite=None` without `secure=True`, CRLF/semicolon/control-char guards, proper multi-header `append(SET_COOKIE)`.
- **Python production APIs**:
  - `sadeh.middleware.csrf` — double-submit cookie CSRF protection with CSPRNG token and constant-time `hmac.compare_digest`.
  - `sadeh.auth` — `hash_password`, `verify_password`, `jwt` (`configure`, `create`, `create_pair`, `verify` — never defaults to a hardcoded weak secret), `require_auth`, `require_role`, `InMemorySessionStore`, `session`.
  - `sadeh.cookies` — `sign_cookie`, `unsign_cookie`.
  - `sadeh.validation` — `Schema`, `fields` (`string`, `email`, `integer`, `number`, `boolean`, `array`, `object`, custom validators, `strip_unknown=True` mass-assignment default), `ValidationError`.
  - `sadeh.cache` — thread-safe in-memory TTL `Cache` with bounded eviction, prefix invalidation, `get_or_set`, and `CacheBackend` protocol for optional Redis.

## Test Results

- `cargo test -p sadeh-core`: **26 passed, 0 failed** (`1.06s`, 0 warnings).
- `maturin develop --release`: rebuilt and installed `sadeh-0.1.0-cp314-cp314-win_amd64.whl` cleanly.
- `python -m unittest discover -s tests/python -v`: **20 passed, 1 expected skip** (`1.880s`), covering Phases 1–4.

## Real Benchmark (Windows 11, CPython 3.14.3, Release Build, Single Process)

External keep-alive client (Node.js `http.Agent`, concurrency=32):

| Route | Requests | Elapsed (s) | RPS | p50 (ms) | p95 (ms) | p99 (ms) | Errors |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `/plain` (sync JSON) | 20,000 | 0.807 | **24,781.4** | 1.111 | 2.319 | 4.138 | 0 |
| `/sec/small` (`security_headers` + `rate_limit` + `compress`) | 20,000 | 0.855 | **23,390.1** | 1.236 | 2.104 | 3.427 | 0 |
| `/sec/large` (1+ KB JSON, no `Accept-Encoding: gzip` sent) | 10,000 | 0.506 | **19,776.3** | 1.441 | 2.694 | 3.754 | 0 |

- Server RSS after 50,000 requests: **`5.69 MB`** (`WorkingSet64`).
- Note: `/sec/large` measured middleware pass-through without gzip requested by the client; gzip-accepted throughput will be benchmarked alongside competitor frameworks in Phase 6.

## Honest Scope Notes

- `InMemorySessionStore`, `Cache`, and `RateLimitMiddleware` are single-process, in-memory stores (not durable across restarts or shared across worker processes); use Redis/DB-backed stores via the documented protocols when scaling horizontally.
- `compress()` currently implements `gzip` via pure-Rust `flate2` (brotli/zstd can be added as optional features in Phase 6).
- `jwt` currently supports HS256 with strict algorithm pinning (asymmetric RS256/EdDSA can be added when needed).
