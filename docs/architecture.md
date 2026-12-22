# Sadeh Architecture

This document defines the architecture, project structure, technical decisions (ADRs), and phased roadmap for **Sadeh**.

---

## 1. High-Level Architecture

Sadeh separates runtime-agnostic Rust infrastructure from the thin Python binding layer and developer-facing Python API:

```text
+-------------------------------------------------------------------+
|  Python Developer API (`python/sadeh`)                            |
|  App, Router, errors — Express-style function calls, NO decorators|
+-------------------------------------------------------------------+
                                |
                   (Single-shot registration at boot;
                    minimal per-request lazy extraction)
                                v
+-------------------------------------------------------------------+
|  PyO3 Binding Layer (`crates/sadeh-py` -> `sadeh._core`)          |
|  NativeApp, PyRequest, PyResponse, ServerHandle                   |
|  PyHandlerAdapter (sync pool + async asyncio event loop bridge)   |
+-------------------------------------------------------------------+
                                |
                   (Implements `sadeh_core::HandlerAdapter`;
                    zero PyO3 types leak below this boundary)
                                v
+-------------------------------------------------------------------+
|  Pure Rust Core (`crates/sadeh-core`)                             |
|  Hyper 1.x (HTTP/1.1 + HTTP/2 auto) | Tokio | GracefulShutdown    |
|  Segment radix router (:param, :param?, *wildcard, HEAD->GET)     |
|  ServerConfig, Body limits, Request IDs, Error mapping            |
|  (Future phases: native middleware, multipart streaming, static)  |
+-------------------------------------------------------------------+
```

### Future Runtime Extensibility (No JS Code Today)

`sadeh-core` has **zero** dependency on PyO3 or Python. Its only runtime hook is the `HandlerAdapter` trait:

```rust
pub trait HandlerAdapter: Send + Sync + 'static {
    fn call(
        &self,
        handler_id: HandlerId,
        request: CoreRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CoreResponse, SadehError>> + Send + 'static>>;
}
```

A future JavaScript (or WebAssembly) runtime can implement `HandlerAdapter` in its own binding crate without modifying routing, connection handling, HTTP parsing, streaming, or built-in Rust middleware.

---

## 2. Project Structure

```text
sadeh/
├── Cargo.toml                  # Rust workspace root (resolver = 2, thin LTO release profile)
├── pyproject.toml              # Maturin >= 1.9.4 PEP 517 build configuration
├── README.md
├── docs/
│   ├── architecture.md
│   └── phase-1-setup.md
├── crates/
│   ├── sadeh-core/             # Pure Rust HTTP/routing/server core (NO PyO3)
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── config.rs       # ServerConfig with secure defaults & validation
│   │       ├── error.rs        # SadehError + HTTP status mapping
│   │       ├── handler.rs      # HandlerId + runtime-agnostic HandlerAdapter trait
│   │       ├── request_id.rs   # Fast lock-free request ID generator & validator
│   │       ├── http/
│   │       │   ├── mod.rs
│   │       │   ├── request.rs  # CoreRequest + Params (SmallVec)
│   │       │   └── response.rs # CoreResponse + CoreBody (Empty / Full; Stream in Phase 3)
│   │       ├── router/
│   │       │   ├── mod.rs
│   │       │   ├── method.rs   # HttpMethod, MethodMask (bitmask + Allow header)
│   │       │   └── tree.rs     # Segment radix trie, optional param expansion, HEAD->GET
│   │       └── server/
│   │           ├── mod.rs
│   │           ├── shutdown.rs # ShutdownController + GracefulShutdown integration
│   │           ├── service.rs  # Hyper Service -> routing -> body limit -> timeout -> adapter
│   │           └── listener.rs # TcpListener + Semaphore conn cap + auto HTTP/1.1 & HTTP/2
│   └── sadeh-py/               # PyO3 0.30 cdylib (`sadeh._core`)
│       ├── Cargo.toml
│       └── src/
│           ├── lib.rs          # #[pymodule] _core
│           ├── json.rs         # Direct PyObject -> JSON UTF-8 bytes & JSON -> PyObject
│           ├── request.rs      # PyRequest (lazy headers/query/cookies/body extraction)
│           ├── response.rs     # PyResponse (fluent API, double-send guard, direct bytes)
│           ├── runtime.rs      # Dedicated asyncio loop thread + oneshot reply bridge
│           ├── adapter.rs      # PyHandlerAdapter (sync via spawn_blocking; async via loop)
│           └── app.rs          # NativeApp + ServerHandle (background start/stop + listen)
├── python/
│   └── sadeh/
│       ├── __init__.py         # Exports App, Router, errors
│       ├── _native.py          # Single import point for sadeh._core (actionable error)
│       ├── app.py              # Express-style App (no decorators)
│       ├── router.py           # Express-style Router (nesting, prefix join, validation)
│       ├── errors.py           # Developer-friendly exception hierarchy
│       └── py.typed
├── examples/
│   └── hello.py
└── tests/
    └── python/
        ├── test_phase1_api.py  # Pure Python API & contract tests (no build needed)
        └── test_phase1_http.py # Live HTTP integration tests against compiled sadeh._core
```

Modules for Phases 2–5 (`middleware`, `uploads`, `auth`, `validation`, `cache`, `jobs`, `ws`) are added only when actually implemented — no empty stubs or fake exports.

---

## 3. Key Technical Decisions (ADRs)

### ADR-001: Hyper 1.x + `hyper-util` `auto::Builder` + Tokio
- **Why:** Hyper 1.x is industry-standard, low-allocation, HTTP/1.1 + HTTP/2 capable, and composes cleanly with `GracefulShutdown`, `TokioIo`, `TokioTimer`, and bounded body reading (`http_body_util::Limited`).
- **Keep-alive caveat:** `http1().header_read_timeout(...)` interacts with idle keep-alive sockets once a timer is attached. Sadeh defaults `header_read_timeout` to `30s` (slow-loris mitigation) and exposes it as `Option<Duration>` so operators behind proxies can tune or disable it explicitly.

### ADR-002: Custom Segment Trie Router with Flattened Sub-Routers
- **Why:** Express supports static priority, `:param`, optional `:param?`, wildcards `*` / `*name`, `ALL`, and conflicting parameter names on sibling routes (e.g. `/users/:id/posts` and `/users/:user_id/profile`). Storing parameter names on the **route entry** (not on the trie node) eliminates sibling-name conflicts. Expanding `:param?` and flattening mounted `Router` prefixes at build time removes runtime nesting overhead.
- **Lookup semantics:**
  1. Static segment match first
  2. Parameter segment match second
  3. Wildcard match last (matches remaining segments)
  4. Backtracks across static -> param -> wildcard if a branch fails to match the HTTP method, collecting `allowed_mask` for accurate `405 Method Not Allowed` + `Allow` headers.
  5. `HEAD` falls back to `GET` (and `all`), preserving `Content-Length` and stripping the body.
  6. `ALL` runs only if no explicit method handler matches on that route.
- **Zero-lock hot path:** `RouteTable` is finalized into an immutable `Arc<RouteTable>` before accepting connections.

### ADR-003: Execution Model — Never Stall Tokio I/O Workers on Python
- Handlers are classified at registration time (`inspect.iscoroutinefunction`).
- **Sync handlers (`def handler(req, res):`)** run on Tokio's blocking pool (`tokio::task::spawn_blocking`) which calls `Python::attach(...)`. Hyper I/O worker threads stay free to accept, parse, and flush bytes for other connections.
- **Async handlers (`async def handler(req, res):`)** are dispatched to a lazily started dedicated Python `asyncio` event loop thread via `loop.call_soon_threadsafe(...)`. Completion sends the `CoreResponse` back over a `tokio::sync::oneshot` channel with zero polling.
- **Future Phase 6 optimization:** Multi-process workers (`SO_REUSEPORT` on Unix / shared socket reuse) to scale across cores under CPython's GIL, plus lock-free queue batching to amortize `call_soon_threadsafe` wakeups. Free-threaded Python (`3.13t`/`3.14t`) is supported cleanly by PyO3 0.30's `Python::attach` / `py.detach` APIs.

### ADR-004: Minimize Boundary Crossings & Copying
- `PyRequest` stores the `CoreRequest` and lazily materializes `headers`, `query`, `cookies`, `params`, and decoded `body` only when accessed, caching them per request.
- `PyResponse` accumulates status/headers/body directly in Rust; calling `res.status(201).json(data)` performs one status integer write and one JSON encode directly into `bytes::Bytes`, guarded against double-sends (`ResponseAlreadySentError`).
- Built-in JSON encoder in `sadeh-py/src/json.rs` walks Python primitives (`None`, `bool`, `int`, `float`, `str`, `list`, `tuple`, `dict`) directly into a `Vec<u8>` buffer (rejecting `NaN`/`Infinity` per RFC 8259), avoiding a temporary Python `str` allocation. It will be benchmarked directly against CPython's C `_json` module in Phase 6 and adjusted if measurements favor `_json` for any workload shape.

### ADR-005: PyO3 0.30 Without Deprecated `extension-module` Feature
- Modern PyO3 (0.30.x) supports Python 3.10–3.14 and deprecates the static `extension-module` Cargo feature. `maturin >= 1.9.4` handles extension linkage automatically while keeping `cargo test` functional.

### ADR-006: Security-by-Default Configuration
- Default bind address: `127.0.0.1:3000` (explicitly opt into `0.0.0.0`).
- Default `max_body_bytes`: `10 MiB` (returns `413 Payload Too Large` before allocating unbounded memory).
- Default `max_connections`: `4096` (enforced via `tokio::sync::Semaphore`).
- Default `request_timeout`: `30s` (returns `504 Gateway Timeout`).
- Default `trust_proxy`: `false` (does not blindly trust `X-Forwarded-For`).
- Incoming `x-request-id` headers are validated (printable ASCII, <= 128 bytes) before echoing; otherwise a fresh ID is generated.
- Unhandled Python exceptions return a generic `500 Internal Server Error` JSON response without leaking tracebacks over HTTP (stack traces are logged to stderr in Phase 1; structured logger arrives in Phase 2).
- Route parameter values reject or safely preserve encoded separators (no accidental path traversal from `%2F`).

---

## 4. Implementation Roadmap

| Phase | Scope | Exit Gate |
|---|---|---|
| **Phase 1 — Foundation** | Workspace, `sadeh-core` (Hyper 1.x HTTP/1.1 + HTTP/2, radix router, config, request IDs, timeouts, conn limits, graceful shutdown), `sadeh-py` (PyO3 0.30, lazy `PyRequest`, fluent `PyResponse`, sync + async bridge), Python `App` / `Router`, unit + live HTTP tests | `cargo test`, `maturin develop`, Python API & live HTTP tests pass, baseline req/s measured |
| **Phase 2 — Core Features** | Hybrid Rust/Python middleware pipeline (`app.use`, route-specific middleware, ordering, error propagation), native CORS, JSON & URL-encoded parsers, logger, error middleware, request timeout & body-limit overrides | All middleware & error tests pass, Rust-only vs Python middleware overhead measured |
| **Phase 3 — Uploads & Files** | Streaming multipart parser in Rust (`CoreBody::Stream`), temp-file offloading, `upload()` / `upload.multiple()` / fields, `UploadedFile` API, MIME/ext/size/traversal guards, `res.send_file`, `res.download`, static file serving (ETag, Last-Modified, Range, Cache-Control), optional S3 adapter | Large-file streaming memory test (constant RSS), malformed multipart & traversal security tests pass |
| **Phase 4 — Production Features** | Security headers, rate limiter (token bucket / sliding window in Rust), gzip/brotli compression, cookies & signed sessions, Argon2id password hashing, JWT (access/refresh), RBAC middleware, CSRF option, schema `Validation`, in-memory TTL `Cache` (+ optional Redis) | Security test suite & auth/validation/cache integration tests pass |
| **Phase 5 — Advanced Features** | WebSockets (`app.websocket(path, handler)` — no decorator), rooms/broadcast/heartbeat, in-process background tasks (explicitly distinguished from durable queues), optional DB integration helpers, OpenAPI generation, metrics | WS concurrency tests, task retry/failure tests, integration docs verified |
| **Phase 6 — Optimization & Release** | Profiling (`flamegraph` / `cargo bench`), multi-worker process mode, queue batching, reproducible benchmarks vs FastAPI / Starlette / Flask / Express / Fastify with real hardware & version metadata, cross-platform wheels (Windows/Linux/macOS via CI), full docs & PyPI release | Verified reproducible benchmarks published, wheels tested across Python 3.10–3.14 |
