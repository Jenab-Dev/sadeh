# Sadeh API Reference

All public APIs are decorator-free.

## Core (`sadeh`)

### `App(**config)`
- `max_connections: int = 4096`
- `max_body_bytes: int = 10 * 1024 * 1024`
- `request_timeout: float = 30.0`
- `header_read_timeout: float = 10.0`
- `keep_alive: bool = True`
- `shutdown_timeout: float = 10.0`
- `enable_request_id: bool = True`
- `trust_proxy: bool = False`
- `ws_heartbeat_interval: float | None = 30.0`

**Methods:**
- `get`, `post`, `put`, `patch`, `delete`, `options`, `head`, `all(path, *handlers, summary=None, description=None, tags=None, request_schema=None, responses=None)`
- `use(prefix_or_item, *items)` — mount `Router`, Rust-native middleware, or custom Python middleware (`(req, res, next)`).
- `websocket(path, handler, *, auth=None)` — register RFC 6455 WebSocket handler (`async def handler(ws)`).
- `register(plugin, **options)` — invoke `plugin(app, **options)`.
- `on_error(handler)` — register `(err, req, res)` handler.
- `on_startup(hook)` / `on_shutdown(hook)` — lifecycle callbacks.
- `enable_metrics(path="/metrics")` — expose Rust-native Prometheus metrics.
- `enable_openapi(json_path="/openapi.json", *, title, version, description=None)` — serve OpenAPI 3.1 JSON.
- `start(port=3000, host="127.0.0.1") -> ManagedServerHandle`
- `listen(port=3000, host="127.0.0.1", callback=None)`

### `Router`
Same routing verbs, `use(...)`, and `websocket(...)` as `App`.

### `static(root, *, index="index.html", cache_control="public, max-age=3600", etag=True, last_modified=True, dotfiles="deny")`
Rust-native static file middleware with streaming, MIME detection, `ETag`, `Last-Modified`, conditional `304`, single-range and multi-range `Range` (`206` / `multipart/byteranges` / `416`, capped at 32 ranges), and traversal/dotfile/symlink-escape protection.

## Middleware (`sadeh.middleware`)

**Rust-native (zero Python crossing):**
- `cors(origins="*", methods=None, allowed_headers="*", expose_headers=None, allow_credentials=False, max_age=600)`
- `json_parser(limit="10MB", strict=False)`
- `urlencoded(limit="1MB", max_fields=1000)`
- `logger(format="dev", skip_paths=None)` (`"dev"`, `"tiny"`, `"json"`)
- `security_headers(content_type_options=True, frame_options="DENY", referrer_policy="...", dns_prefetch_control="off", content_security_policy="default-src 'self'", permissions_policy="...", hsts_max_age=None, hsts_include_subdomains=True)`
- `rate_limit(max_requests=100, window="1m", key_header=None, max_tracked_keys=50_000, message="Too Many Requests")`
- `compress(min_size="1KB", level=6, gzip=True, brotli=True, brotli_quality=4)` — Brotli (`br`, pure-Rust `brotli 9`) and gzip (`flate2`) with `Accept-Encoding` quality (`q`) negotiation.
- `ip_filter(allow=None, deny=None)` — IPv4/IPv6 exact + CIDR.
- `body_limit(limit)` — `PreRoute` (`Content-Length`) + `PostBody` limit.

**Python:**
- `csrf(cookie_name="sadeh_csrf", header_name="X-CSRF-Token", secure=True, same_site="Lax")`

**Utilities:** `parse_size(value)`, `parse_duration(value)`.

## File Uploads (`sadeh.uploads`)

- `upload(field_name, *, max_size="10MB", allowed_types=None, allowed_extensions=None, destination=None, temp_dir=None, filename="secure", url_prefix=None, required=False)`
- `upload.multiple(field_name, *, max_files=10, ...)`
- `upload.fields([{"name": "avatar", "max_count": 1}, ...], ...)`
- `UploadedFile`: `field_name`, `filename`, `original_filename`, `content_type`, `size`, `extension`, `path`, `url`, `saved`, `await file.save(destination=None, filename=None)`, `await file.delete()`.
- `StorageAdapter` protocol and built-in `LocalStorage`.
- Optional cloud adapters (zero mandatory core deps):
  - `sadeh.uploads.s3.S3Storage` (`pip install sadeh[s3]`, supports `endpoint_url` for MinIO/R2/S3-compatible stores)
  - `sadeh.uploads.cloudinary.CloudinaryStorage` (`pip install sadeh[cloudinary]`)

## Response Streaming (`res.stream`)

- `res.stream(source, *, content_type="application/octet-stream")` supports both **sync iterables/generators** and **async iterables/async generators** (`async def`) with bounded backpressure and client-disconnect cleanup.

## Authentication & Cookies (`sadeh.auth`, `sadeh.cookies`)

- `hash_password(password)` / `verify_password(password, hashed)` (Rust Argon2id)
- `generate_ed25519_keypair() -> (private_key_b64, public_key_b64)` (Rust CSPRNG Ed25519)
- `jwt.configure(secret=..., algorithm="HS256", private_key=..., public_key=...)`, `jwt.create(payload, *, expires="1h", secret=None, private_key=None, algorithm=None, token_type="access", issuer=None, audience=None)`, `jwt.create_eddsa(...)`, `jwt.create_pair(...)`, `jwt.verify(...)`, `jwt.verify_eddsa(...)` (`HS256` and `EdDSA` with strict `alg` pinning)
- `require_auth(*, secret=None, cookie_name=None, signed_cookie=False, expected_type="access", issuer=None, audience=None, leeway=0)`
- `require_role(*roles, claim="role")`
- `session(*, secret, store=None, cookie_name="sadeh_sid", ttl="24h", secure=True, http_only=True, same_site="Lax")` (`.create(res, data)`, `.destroy(req, res)`)
- `sign_cookie(value, secret)`, `unsign_cookie(signed, secret)`

## Validation (`sadeh.validation`)

- `Schema(definition, *, strip_unknown=True)` → `.validate(payload)` raising `ValidationError(errors=...)`
- `fields`: `string`, `email`, `integer`, `number`, `boolean`, `array`, `object`

## Caching (`sadeh.cache`)

- `Cache(ttl=300.0, max_size=10_000)`: `get`, `set`, `has`, `delete`, `invalidate_prefix`, `get_or_set`, `clear`
- `CacheBackend` protocol for external stores
- Optional `sadeh.cache.redis` (`pip install sadeh[redis]`, JSON-serialized, never `pickle`): `RedisCache`, `RedisSessionStore`, `RedisJobQueue`

## Jobs (`sadeh.jobs`)

- `task(fn, *, name=None, queue="default", retries=0, retry_delay=0.5, max_backoff=30.0, on_failure=None, runner=None)` → `await t.delay(*args, delay=0.0, **kwargs)`
- `InMemoryJobRunner` *(non-durable, in-process)* and `JobQueueBackend` protocol
- `sadeh.jobs.sqlite_queue.SQLiteJobQueue(path="sadeh_jobs.db")` — durable single-node queue (stdlib `sqlite3`, WAL mode, atomic `BEGIN IMMEDIATE` claiming, lease recovery, retry/backoff, survives restarts)

## Database (`sadeh.db`)

- `SQLiteDatabase(path=":memory:")`: `execute`, `fetch_all`, `fetch_one`, `transaction()`, `close()`.

## OpenAPI (`sadeh.openapi`)

- `generate_openapi(app, *, title="Sadeh API", version="1.0.0", description=None)`

## WebSocket (`ws` object inside `app.websocket` handlers)

- Properties: `id`, `path`, `url`, `ip`, `params`, `query`, `headers`, `cookies`, `user`, `closed`
- Sync helpers: `get(name)`, `join(room)`, `leave(room)`, `broadcast(data, *, room=None, exclude_self=False)`, `broadcast_json(data, *, room=None, exclude_self=False)`
- Async methods: `await send_text(text)`, `await send_bytes(data)`, `await send_json(obj)`, `await receive()`, `await receive_text()`, `await receive_bytes()`, `await receive_json()`, `await close(code=1000, reason=None)`
