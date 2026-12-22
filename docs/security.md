# Security Guide

Every security claim below corresponds to implemented, tested behavior in Sadeh v0.1.0.

## Built-In Protections & Defaults

- **Bounded inputs & DoS limits:** `max_body_bytes = 10 MiB` (`413`), `max_connections = 4096`, `request_timeout = 30s` (`504`), `header_read_timeout = 10s` (slow-header mitigation), per-prefix `body_limit(...)`, and bounded `rate_limit(...)` map eviction.
- **Header & cookie injection guards:** Invalid header names, CRLF (`\r`/`\n`), semicolons in cookies, and invalid redirect URLs raise `ValueError`.
- **CORS safety:** `allow_credentials=True` cannot be combined with wildcard origin `"*"`. `Vary: Origin` is emitted for explicit origin lists.
- **Passwords & tokens:** Argon2id (`argon2 0.5`) with OS CSPRNG salt (`py.detach` so CPU hashing does not stall Python threads). JWT supports `HS256` (constant-time HMAC-SHA256) and `EdDSA` (`Ed25519`, pure-Rust `ed25519-dalek 2`), strictly pinning `alg` per verifier (rejects `alg: none` and `HS256`↔`EdDSA` cross-algorithm confusion) with `exp`/`nbf`/`iss`/`aud` checks. No hardcoded weak JWT secrets exist.
- **WebSocket authentication:** Passing `auth=` to `app.websocket(path, handler, auth=fn)` executes **before** the RFC 6455 `101 Switching Protocols` handshake; falsy/`None` rejects immediately with HTTP `401 Unauthorized`.
- **Safe serialization in optional adapters:** `RedisCache`, `RedisSessionStore`, `RedisJobQueue`, and `SQLiteJobQueue` use JSON serialization exclusively (never `pickle`), and `RedisCache.clear()` scans by prefix instead of calling `FLUSHDB`.
- **Cookies & CSRF:** `res.cookie()` defaults to `HttpOnly=True`, `SameSite="Lax"`, `Secure=True`; rejects `SameSite=None` without `secure=True`. `csrf()` implements double-submit cookies with CSPRNG tokens and `hmac.compare_digest`.
- **Upload hardening:** Streaming multipart parsing directly to temp files, size/count limits, `filename="secure"` (OS CSPRNG via `getrandom 0.4`), path-separator/null-byte/Windows reserved-name sanitization, `safe_join_within` directory confinement, and RAII cleanup of unsaved/failed temp files.
- **Static file hardening:** Rejects `..`, null bytes, backslashes, percent-encoded separators (`%2e%2e`, `%2f`, `%5c`), dotfiles by default (`dotfiles="deny"`), and canonicalizes paths to block symlinks escaping the root directory.
- **IP spoofing safety:** `trust_proxy=False` by default so `req.ip`, `rate_limit`, and `ip_filter` use the actual TCP peer address unless explicitly configured otherwise.
- **Error hygiene:** Unhandled exceptions return a generic `500` JSON response without leaking Python tracebacks to clients.
- **Mass-assignment protection:** `Schema(..., strip_unknown=True)` strips undeclared fields by default.

## Application-Level Guidance

- **SQL injection:** Always pass query parameters separately (`db.fetch_one("SELECT ... WHERE email = ?", (email,))` for SQLite; `%s` / `$1` for Postgres/MySQL). Never interpolate `req.body`, `req.query`, or `req.params` into SQL strings.
- **XSS mitigation:** Return JSON APIs with `res.json(...)`. If rendering HTML templates, always escape untrusted output and keep a restrictive `Content-Security-Policy` via `security_headers(...)`.
- **Upload content inspection:** `allowed_types` checks the multipart part's declared `Content-Type` header (which clients can forge). For untrusted uploads, combine `allowed_types` + `allowed_extensions` with server-side magic-byte/image-decoder validation, and serve user uploads from an isolated domain or with `Content-Disposition: attachment`.
- **HSTS:** Enable `security_headers(hsts_max_age=31536000)` only when running behind HTTPS in production.
- **Single-process stores:** `InMemorySessionStore`, `Cache`, `RateLimitMiddleware`, and `InMemoryJobRunner` are in-memory and non-persistent. Use `SQLiteJobQueue` for durable single-node jobs, or `RedisCache` / `RedisSessionStore` / `RedisJobQueue` (`pip install sadeh[redis]`) for multi-worker/distributed deployments.
