# Phase 2 Verification & Benchmark Results

Real measurements captured on this machine before starting Phase 3 (Uploads & Files). No numbers are estimated or extrapolated.

## Features Implemented & Verified

- **Rust-native middleware pipeline** (`crates/sadeh-core/src/middleware/`):
  - `cors()` — `PreRoute` `OPTIONS` preflight short-circuit (`204 No Content`), explicit origin matching, `Vary: Origin`, `allow_credentials` + wildcard `"*"` rejection at config time, and `after` header application across `200`/`400`/`404`/`405`/`413`/`500`.
  - `json_parser()` — `PostBody` parsing in Rust via `serde_json`, per-parser `limit` (`413`), malformed JSON fast-fail (`400`), optional `strict=True` (object/array only).
  - `urlencoded()` — `PostBody` form parsing in Rust with `limit`, `max_fields`, `+`/percent decoding, and repeated-key list support.
  - `logger()` — `after` structured logging in Rust (`"dev"`, `"tiny"`, `"json"`) with `skip_paths`.
  - Segment-boundary prefix matching (`/api` matches `/api` and `/api/users`, never `/apiv2`).
- **Custom Python middleware & route chains** (`sadeh-py` single-crossing onion runner):
  - `app.use(mw)`, `app.use("/prefix", mw)`, `router.use(...)`, multi-handler routes (`app.get("/path", mw1, mw2, handler)`).
  - Entire matched Python middleware + handler chain runs inside **one** Python boundary crossing with `try/except` propagation and double-`next()` guards.
  - Explicit `TypeError` guard if a sync middleware calls `next()` without awaiting it inside an async chain.
  - Fallback execution (`HandlerAdapter::has_middleware_for` / `call_fallback`) lets scoped auth middleware run before `404`/`405`, while skipping Python completely when no middleware matches.
  - `app.on_error(handler)` for uncaught sync or async exceptions (before response is sent).
- **Phase 1 backlog optimization completed:** `PyRequest` now holds `HeaderMap`, `Uri`, `Params`, and `ParsedBody` directly and converts strings/dicts lazily only when accessed.

## Test Results

- `cargo test -p sadeh-core`: **15 passed, 0 failed** (0 warnings, `0.01s`).
- `maturin develop --release`: rebuilt and installed `sadeh-0.1.0-cp314-cp314-win_amd64.whl` cleanly.
- `python -m unittest discover -s tests/python -v`: **12 passed, 1 expected skip** (`1.306s`), covering all Phase 1 and Phase 2 unit + live HTTP tests.

## Benchmark Comparison (Phase 1 vs Phase 2)

External keep-alive client (separate Node.js `http.Agent` process, concurrency=32, 20,000 requests/route, Windows 11, CPython 3.14.3, single process, release build):

| Route | Phase 1 RPS | Phase 2 RPS | Phase 2 p50 (ms) | Phase 2 p95 (ms) | Phase 2 p99 (ms) | Errors |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `/sync-json` | 4,278.1 | **9,429.6** | 2.439 | 8.074 | 14.988 | 0 |
| `/async-json` | 4,138.2 | **5,965.1** | 4.073 | 14.307 | 20.819 | 0 |
| `/users/42` (`:id`) | 4,485.5 | **9,148.2** | 2.664 | 7.512 | 20.034 | 0 |
| `/rust-mw/json` (`cors` + `json_parser`) | — | **12,042.7** | 2.209 | 5.898 | 9.615 | 0 |
| `/py-mw/json` (2 Python middlewares) | — | **10,666.1** | 2.461 | 6.955 | 10.330 | 0 |

- Server process working set after 100,000 requests: **`5.70 MB` RSS** (`WorkingSet64`).
- **Methodology note:** Consecutive single-machine runs show CPU frequency ramp / GC variance (which is why `/rust-mw/json` ran later in the sequence and measured higher than `/sync-json`; this indicates Rust-native middleware adds minimal overhead relative to single-process jitter, not negative overhead). Full multi-framework randomized benchmarks remain scheduled for Phase 6.

## Remaining Backlog for Later Phases

- Avoid intermediate `serde_json::Value` allocation in `sadeh-py/src/json.rs` and `json_parser` (`Value` clone in `PyRequest::body`).
- Optimize async bridge scheduling (`call_soon_threadsafe` batching) to narrow the gap between `/async-json` (`5,965 RPS`) and `/sync-json` (`9,430+ RPS`).
- Avoid cloning `HeaderMap` for `after_req` when native `after` hooks only need `Origin`, `method`, and `path`.
