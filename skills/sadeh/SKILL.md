---
name: sadeh
description: Build fast, production-ready Python backends with Sadeh (v0.1.3) — the Express.js-style Python framework powered by a Rust-native Hyper/Tokio core. Use whenever creating, editing, debugging, or reviewing Sadeh apps, routes, middleware, streaming file uploads, Argon2id/JWT auth, validation schemas, WebSockets, caches, background jobs, SQLite helpers, Prometheus metrics, or OpenAPI specs.
---

# Sadeh Framework Skill (`v0.1.3`)

Sadeh is an Express.js-style Python backend framework backed by a runtime-agnostic Rust core (`sadeh-core` + PyO3 `sadeh._core`). Core installation (`pip install sadeh`) has zero mandatory Python dependencies.

## Non-Negotiable Rules

1. **NO decorators anywhere in Sadeh code.** Never write `@app.get(...)`, `@app.post(...)`, `@app.websocket(...)`, `@task`, or `@router.get(...)`. Always register routes, WebSockets, and tasks using plain function calls:
   - `app.get("/path", handler)`
   - `app.websocket("/ws", ws_handler, auth=auth_fn)`
   - `send_email = task(send_email_fn, retries=3)`
2. **No mandatory class-based controllers or DI.** Write plain functions `(req: Request, res: Response)`.
3. **Always type handler parameters** for full IDE/Pylance autocomplete (using the bundled `sadeh/_core.pyi` stubs):
   ```python
   from sadeh import App, Request, Response, WebSocket

   def get_user(req: Request, res: Response):
       res.json({"id": req.params["id"]})

   async def chat(ws: WebSocket):
       await ws.send_json({"connected": True})
   ```
4. **Never swallow exceptions or fake security defaults.** Never hardcode weak JWT secrets; use `os.environ["SADEH_JWT_SECRET"]` or `generate_ed25519_keypair()`.
5. **Do NOT put long blocking I/O inside `def` handlers.** Since `v0.1.0+` inline single-GIL optimization, pure-sync `def` handlers execute inline on the Tokio worker thread for maximum throughput (`~19.7k` steady RPS). Use `async def` (with async drivers or `asyncio.to_thread`) for blocking I/O, slow DB calls, or network requests.

## Quick Start

```python
from sadeh import App, Request, Response, Router
from sadeh.middleware import cors, json_parser, logger, security_headers, compress

app = App()
app.use(security_headers())
app.use(cors())
app.use(json_parser(limit="10MB"))
app.use(compress(min_size="1KB", gzip=True, brotli=True))
app.use(logger(format="dev", skip_paths=["/health", "/metrics"]))

def health(req: Request, res: Response):
    res.json({"status": "ok"})

def create_user(req: Request, res: Response):
    res.status(201).json({"created": req.body})

users = Router()
users.post("/", create_user)

app.get("/health", health)
app.use("/api/users", users)

if __name__ == "__main__":
    app.listen(3000, reload=True)  # remove reload=True in production
```

## Simple v0.2.0 APIs (Always Prefer These!)

```python
import os
from sadeh import App, Request, Response, upload, validate, auth, oauth

app = App()
auth.setup(secret=os.environ["SADEH_JWT_SECRET"])

# 1. Shorthand validation middleware (auto-returns 400 JSON, strips unknown fields!)
def register(req: Request, res: Response):
    pw_hash = auth.hash(req.body["password"])
    res.created({"token": auth.token({"sub": req.body["email"], "role": "user"})})

app.post("/register", validate({
    "email": "email",
    "password": "string|min:8",
    "age": "int|min:18?",  # optional with '?' or '|optional'
}), register)

# 2. Protected routes (JWT + optional role check in one call)
app.get("/me", auth.protect(), lambda req, res: res.ok(req.user))
app.get("/admin", auth.protect(role="admin"), lambda req, res: res.ok({"admin": True}))

# 3. Universal OAuth 2.0 / OIDC (PKCE S256 + CSRF state cookie built in!)
# Presets: google, github, discord, microsoft, gitlab, spotify, slack, linkedin, twitch, facebook, twitter, openid, provider
oauth.github(
    app,
    client_id=os.environ["GITHUB_ID"],
    client_secret=os.environ["GITHUB_SECRET"],
    redirect_uri="http://127.0.0.1:3000/auth/github/callback",
    on_success=lambda user, req, res: res.ok({"user": user, "token": auth.token({"sub": user["id"]})}),
)

# 4. Event-based WebSocket rooms (zero while-loops, zero try/finally!)
chat = app.room("/ws/:room", auth=auth.ws_auth)
chat.on("join", lambda ws: ws.emit({"joined": ws.user}))
chat.on("message", lambda ws, msg: ws.emit({"from": ws.user, "msg": msg}))
chat.on("typing", lambda ws, data: ws.emit(data, event="typing", exclude_self=True))

# 5. Response sugar
# res.ok(data) | res.created(data) | res.html("<h1>Hi</h1>") | res.error(404, "Missing") | res.error("Bad input")
```

## Core Surface Reference

- **App config:** `App(max_connections=4096, max_body_bytes=10*1024*1024, request_timeout=30.0, header_read_timeout=10.0, keep_alive=True, shutdown_timeout=10.0, enable_request_id=True, trust_proxy=False, ws_heartbeat_interval=30.0)`
- **App methods:** `get`, `post`, `put`, `patch`, `delete`, `options`, `head`, `all`, `use`, `websocket(path, handler, *, auth=None)`, `register(plugin, **opts)`, `on_error(fn)`, `on_startup(fn)`, `on_shutdown(fn)`, `enable_metrics("/metrics")`, `enable_openapi("/openapi.json", title=..., version=...)`, `start(port=3000, host="127.0.0.1")`, `listen(port=3000, host="127.0.0.1", reload=False)`
- **Routing:** Static > `:param` > `:optional?` > `*wildcard`. Nested routers flatten at boot with zero runtime overhead. `HEAD` auto-falls back to `GET` preserving `Content-Length`. Unmatched methods return `405` with `Allow`.
- **Request (`req`, lazy):** `method`, `path`, `url`, `ip`, `request_id`, `params`, `query`, `headers`, `get(name)`, `cookies`, `raw_body`, `body`, `file`, `files`, `user`
- **Response (`res`, fluent):** `status(code)`, `set(k, v)` / `header(k, v)`, `get(k)`, `json(obj)`, `send(data)`, `empty(status=204)`, `redirect(url, status=302)`, `send_file(path, ...)`, `download(path, filename=None, ...)`, `stream(sync_or_async_iterable, content_type=...)`, `cookie(name, val, ...)`, `clear_cookie(name, ...)`
  - Double-send raises `ResponseAlreadySentError`. Header CRLF raises `ValueError`.
- **Rust-native middleware (`sadeh.middleware`):**
  `cors`, `json_parser`, `urlencoded`, `logger`, `security_headers`, `rate_limit`, `compress` (`br`/`gzip`), `ip_filter`, `body_limit`, plus Python `csrf`.
- **Static files (`sadeh.static`):**
  `static(root, *, index="index.html", cache_control="public, max-age=3600", etag=True, last_modified=True, dotfiles="deny")` — supports `ETag`, `Last-Modified`, `304`, single & multi-range `206 multipart/byteranges` (capped at 32 ranges), traversal & symlink protection.
- **Streaming uploads (`sadeh.uploads`):**
  `upload(field, ...)`, `upload.multiple(field, max_files=10, ...)`, `upload.fields([...])`, `UploadedFile` (`await file.save("uploads/")`, `await file.delete()`), `LocalStorage`, optional `sadeh.uploads.s3.S3Storage` (`pip install sadeh[s3]`), `sadeh.uploads.cloudinary.CloudinaryStorage` (`pip install sadeh[cloudinary]`).
- **Auth (`sadeh.auth`):**
  `hash_password`, `verify_password` (Rust Argon2id), `generate_ed25519_keypair`, `jwt` (`HS256` & `EdDSA` with strict `alg` pinning), `require_auth`, `require_role`, `InMemorySessionStore`, `session`.
- **Validation (`sadeh.validation`):**
  `Schema(definition, strip_unknown=True)` + `fields.{string, email, integer, number, boolean, array, object}` + `ValidationError`.
- **WebSockets (`ws: WebSocket`):**
  `auth(req)` runs **before** HTTP `101` upgrade (falsy/`None` rejects with `401`). Methods: `join`, `leave`, `broadcast`, `broadcast_json`, `await send_text/send_bytes/send_json/receive/receive_text/receive_bytes/receive_json/close`.
- **Cache, Jobs & DB:**
  `sadeh.cache.Cache` (in-memory), `sadeh.cache.redis.{RedisCache, RedisSessionStore, RedisJobQueue}` (`pip install sadeh[redis]`, JSON only), `sadeh.jobs.{task, InMemoryJobRunner}`, durable `sadeh.jobs.sqlite_queue.SQLiteJobQueue` (stdlib WAL), `sadeh.db.SQLiteDatabase`.

## Common Pitfalls & Guardrails

1. **`.gitignore` trap:** Always write `/uploads/` (with a leading slash), never `uploads/`, so Python packages named `uploads/` are never ignored.
2. **CORS + credentials:** `cors(origins="*", allow_credentials=True)` raises `ValueError` by design. Specify explicit origins.
3. **Cookies:** `res.cookie(...)` defaults to `http_only=True, secure=True, same_site="Lax"`. Over plain `http://127.0.0.1` in local dev, pass `secure=False`. `SameSite="None"` requires `secure=True`.
4. **SQL injection:** Always use parameterized queries (`db.fetch_one("SELECT ... WHERE email = ?", (email,))`). Never interpolate request values into SQL strings.
5. **Single-process vs durable stores:** `InMemorySessionStore`, `Cache`, `RateLimitMiddleware`, and `InMemoryJobRunner` do not survive restarts or share state across workers. Use `SQLiteJobQueue` (single-node durable) or `Redis*` (multi-worker).
6. **Upload MIME validation:** `allowed_types` checks the multipart header declared by the client; add magic-byte inspection for untrusted public uploads.
7. **Deployment:** Always run behind a TLS reverse proxy (Nginx/Caddy/Envoy) with upstream keep-alive slightly below `header_read_timeout` (e.g., proxy `5s`, Sadeh `10s`). Disable `reload=True` in production.

## Reference Files

See `references/api-cheatsheet.md` for complete parameter signatures and `references/patterns.md` for copy-ready production recipes.
