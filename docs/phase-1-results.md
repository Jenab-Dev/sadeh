# Phase 1 Verification & Baseline Results

Real measurements captured on this machine before moving to Phase 2. No numbers are estimated or extrapolated.

## Environment

- **OS:** Windows 11 (`10.0.26340-SP0`, `AMD64`)
- **CPU:** 12 logical processors
- **Python:** CPython `3.14.3`
- **Rust:** `rustc 1.100.1` / `cargo 1.100.1` (`stable-x86_64-pc-windows-gnu`)
- **Linker:** WinLibs MinGW-w64 UCRT GCC `16.2.0` / `dlltool 2.47`
- **Build tool:** `maturin 1.16.0`, `--release` (`opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`)

## Test Results

- `cargo test -p sadeh-core`: **10 passed, 0 failed** (0 warnings), covering request-ID generation/validation, trie router precedence/backtracking/optional params/named wildcards/percent-decoding/`HEAD` fallback/`405 Allow`, and live Hyper HTTP/1.1 TCP server behavior (`200`, `HEAD`, `404`, `405`, `413`, `x-request-id`, graceful shutdown).
- `python -m unittest discover -s tests/python -v`: **7 passed, 1 expected skip** (`test_missing_native_extension_raises_actionable_error` skips when `sadeh._core` is built), finishing in `1.180s`, including `test_sync_async_routing_request_and_response` and `test_routing_edge_cases_json_guards_and_keep_alive`. Spurious `CancelledError` tracebacks on shutdown are gone.

## Bugs Found & Fixed During Verification

1. `crates/sadeh-core/src/handler.rs`: aligned `HandlerId(pub usize)` and removed unused `RouteTableBuilder` export + duplicate `request_id.rs`.
2. `crates/sadeh-core/src/server/listener.rs`: moved `auto::Builder` into the spawned connection task using `graceful.watcher()` to satisfy `'static` bounds; removed premature client TCP half-close in the loopback unit test.
3. `Cargo.toml`: added `server-graceful` feature on `hyper-util`; removed unused `serde` workspace dependency.
4. `crates/sadeh-py`: marked `PyRequest`, `PyResponse`, `CompletionSender`, and `ServerHandle` as `#[pyclass(..., frozen)]` (they already use `Mutex`, avoiding redundant `RefCell` tracking); wrapped `header_read_timeout` in `Some(...)`.
5. `crates/sadeh-py/src/app.rs`: wrapped `AsyncBridge::start()` inside `py.detach(...)` in both `listen()` and `start_background()` to fix a GIL deadlock caught via `faulthandler`.
6. `crates/sadeh-py/src/runtime.rs`: fixed `asyncio.gather(*pending, return_exceptions=True)` shutdown unpacking and silenced spurious unhandled-exception tracebacks on `asyncio.CancelledError`.

## Baseline Measurements

### A. External Keep-Alive Client (separate process, Node.js `http.Agent`, concurrency=32, 20,000 requests/route)

Eliminates GIL self-contention between load generator and Sadeh server.

| Route | Requests | Errors | Elapsed (s) | RPS | p50 (ms) | p95 (ms) | p99 (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `/sync-json` | 20,000 | 0 | 4.675 | 4,278.1 | 6.873 | 11.984 | 17.559 |
| `/async-json` | 20,000 | 0 | 4.833 | 4,138.2 | 7.516 | 11.652 | 15.358 |
| `/users/42` (`:id`) | 20,000 | 0 | 4.459 | 4,485.5 | 6.718 | 10.540 | 15.078 |
| `/missing-404` (pure Rust, no Python) | 20,000 | 0 HTTP errors (all 404 expected) | 3.638 | 5,497.4 | 5.279 | 10.403 | 18.523 |

- Server process working set after 80,000 requests: **`5.71 MB` RSS** (`WorkingSet64`).

### B. In-Process Script (`benchmarks/phase1_baseline.py`, `http.client` in 8–16 Python threads)

Included for reproducibility (`sync_json`: 2,084.2 RPS, `async_json`: 1,664.3 RPS, `param_json`: 2,161.2 RPS, `async_sleep_1ms`: 1,886.8 RPS — capped by GIL contention with the in-process Python load generator).

## Hot-Path Optimization Backlog (Identified for Later Phases / Phase 6)

1. Avoid intermediate `serde_json::Value` DOM allocation in `crates/sadeh-py/src/json.rs` by writing JSON bytes directly via `serde_json::Serializer` into a reusable buffer.
2. Benchmark external Rust/Tokio load generator (eliminating single-threaded Node.js client ceiling on Windows loopback) alongside FastAPI, Starlette, Flask, Express.js, and Fastify.
3. Reduce per-request `spawn_blocking` / `call_soon_threadsafe` overhead via dedicated Python worker thread / batched event-loop wake queue.
4. Pre-allocate/avoid cloning `params_raw` and `headers_raw` strings eagerly inside `PyRequest::from_core` (keep `CoreRequest` inside `PyRequest` and convert lazily on first access!).
5. Add multi-worker process support for multi-core Python scaling.
