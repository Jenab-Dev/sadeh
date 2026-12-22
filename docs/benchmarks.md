# Sadeh Benchmarks

All numbers below are actual measurements produced on this machine by `benchmarks/compare.py` and `benchmarks/loadgen.mjs` (plus Phase 3 streaming measurements from `docs/phase-3-results.md`). No numbers are fabricated or extrapolated.

## Environment & Methodology

- **OS:** Windows 11 (`10.0.26340-SP0`, `AMD64`)
- **CPU:** 12 logical processors
- **Python:** CPython `3.14.3`
- **Node.js:** `v24.15.0`
- **Rust:** `rustc 1.100.1` (`stable-x86_64-pc-windows-gnu`, release profile: `opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`, `mimalloc 0.1` global allocator in `sadeh-py`)
- **Load Generator:** `benchmarks/loadgen.mjs` fanned out across **4 independent Node.js processes** (`16` keep-alive sockets each = `64` concurrent connections, `300` warmup requests per client) so a single client process never bottlenecks before the server hits its ceiling.
- **Metrics reported:**
  - **Steady-state RPS (`sum_client_rps`):** sum of post-warmup throughput across the 4 client processes.
  - **Wall RPS (`rps`):** total measured requests divided by end-to-end wall time including Node.js process spawn and warmup.
  - **Post-load Worker RSS (MB):** actual worker process `WorkingSet64` after completing all requests (bypassing Windows `.venv\Scripts\python.exe` launcher shims).
- **Reproduce:** `python benchmarks/compare.py`

## Head-to-Head Comparison (6 Frameworks, 4 Clients × 16 Keep-Alive = 64 Conns)

Run performed after hot-path optimizations (`mimalloc`, single-GIL inline sync dispatch, targeted `after` header copy instead of `HeaderMap::clone()`, zero-alloc root middleware path checks, thread-local JSON scratch buffer without recursive `Bound` clones, stack-buffer hex request IDs, and skipping `hasattr("__await__")` on `None`/`Response` returns).

| Framework | Route | Encoding | Reqs | Avg Bytes | Steady RPS | Wall RPS | p50 (ms) | p99 (ms) | Errors | Post-load RSS (MB) |
| --- | --- | :---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Sadeh 0.1.0** *(Rust Hyper + `mimalloc`, `compress` on)* | `/json` | identity | 20,000 | 27 | **19,753.0** | **13,703.6** | **3.024** | **8.508** | 0 | **34.04** |
| **Sadeh 0.1.0** *(async event-loop bridge)* | `/async-json` | identity | 20,000 | 27 | 11,573.5 | 9,072.4 | 5.353 | 10.617 | 0 | **34.04** |
| **Sadeh 0.1.0** | `/users/42` | identity | 20,000 | 11 | **18,910.5** | **14,099.7** | **3.156** | **8.656** | 0 | **34.04** |
| **Sadeh 0.1.0** | `/large` | identity | 10,000 | 1,991 | **17,213.0** | **10,800.2** | 3.547 | **9.240** | 0 | **34.04** |
| **Sadeh 0.1.0** *(Rust `flate2` gzip)* | `/large` | gzip | 10,000 | 86 | **15,091.0** | **9,509.9** | **3.985** | **9.446** | 0 | **34.04** |
| **Sadeh 0.1.0** *(Rust `brotli 9`)* | `/large` | **br** | 10,000 | **55** | 10,530.5 | 7,113.4 | 5.833 | 12.573 | 0 | **34.04** |
| Fastify `5.12.10` *(Node `v24.15.0`, no compression)* | `/json` | identity | 20,000 | 27 | 17,818.7 | 11,933.3 | 3.333 | 9.238 | 0 | 82.10 |
| Fastify `5.12.10` | `/users/42` | identity | 20,000 | 11 | 17,069.6 | 13,005.5 | 3.444 | 9.810 | 0 | 82.10 |
| Fastify `5.12.10` | `/large` | identity | 10,000 | 1,991 | 17,011.4 | 10,713.2 | **3.337** | 14.610 | 0 | 82.10 |
| Express.js `5.3.0` *(Node `v24.15.0`, no compression)* | `/json` | identity | 20,000 | 27 | 9,399.6 | 7,702.0 | 6.329 | 14.982 | 0 | 79.57 |
| Express.js `5.3.0` | `/users/42` | identity | 20,000 | 11 | 9,591.3 | 7,978.3 | 6.441 | 15.163 | 0 | 79.57 |
| Express.js `5.3.0` | `/large` | identity | 10,000 | 1,991 | 9,028.8 | 6,740.1 | 6.710 | 23.187 | 0 | 79.57 |
| Starlette `1.11.2` + Uvicorn `0.58.0` *(1 worker, `GZip`)* | `/json` | identity | 20,000 | 27 | 2,641.0 | 2,304.4 | 23.857 | 37.986 | 0 | 53.43 |
| Starlette `1.11.2` + Uvicorn `0.58.0` | `/users/42` | identity | 20,000 | 11 | 2,494.1 | 2,241.6 | 24.837 | 39.733 | 0 | 53.43 |
| Starlette `1.11.2` + Uvicorn `0.58.0` | `/large` | identity | 10,000 | 1,991 | 2,382.8 | 1,944.6 | 26.203 | 38.066 | 0 | 53.43 |
| Starlette `1.11.2` + Uvicorn `0.58.0` | `/large` | gzip | 10,000 | 82 | 1,813.9 | 1,521.0 | 34.282 | 52.666 | 0 | 53.43 |
| FastAPI `0.168.4` + Uvicorn `0.58.0` *(1 worker, `GZip`)* | `/json` | identity | 20,000 | 27 | 1,993.9 | 1,802.1 | 31.105 | 45.949 | 0 | 65.86 |
| FastAPI `0.168.4` + Uvicorn `0.58.0` | `/users/42` | identity | 20,000 | 11 | 1,744.9 | 1,577.7 | 34.989 | 112.965 | 0 | 65.86 |
| FastAPI `0.168.4` + Uvicorn `0.58.0` | `/large` | identity | 10,000 | 1,991 | 1,361.2 | 1,161.1 | 44.836 | 99.507 | 0 | 65.86 |
| FastAPI `0.168.4` + Uvicorn `0.58.0` | `/large` | gzip | 10,000 | 82 | 1,417.5 | 1,177.8 | 43.878 | 86.462 | 0 | 65.86 |
| Flask `3.1.3` *(Werkzeug dev server)* | `/json` | identity | 4,000 | 28 | 454.5 | 341.7 | 138.060 | 198.088 | 0 | 42.54 |
| Flask `3.1.3` *(Werkzeug dev server)* | `/users/42` | identity | 4,000 | 12 | 470.5 | 355.7 | 136.660 | 162.431 | 0 | 42.54 |
| Flask `3.1.3` *(Werkzeug dev server)* | `/large` | identity | 2,000 | 1,992 | 441.1 | 272.1 | 143.338 | 226.739 | 0 | 42.54 |

### Relative Takeaways (This Run, Same Machine State)

- **vs FastAPI + Uvicorn:** `9.9×` steady RPS on `/json` (`19,753` vs `1,994`), `10.8×` on `/users/42`, `10.6×` on gzipped `/large`, and `1.9×` lower post-load RSS (`34.0 MB` vs `65.9 MB`).
- **vs Starlette + Uvicorn:** `7.5×` steady RPS on `/json`, `8.3×` on gzipped `/large`, and `1.6×` lower post-load RSS (`34.0 MB` vs `53.4 MB`).
- **vs Express.js `5.3.0`:** **`2.1×`** steady RPS on `/json` (`19,753` vs `9,400`), **`2.0×`** on `/users/42`, **`1.9×`** on `/large`, with **`2.3×` lower RSS** (`34.0 MB` vs `79.6 MB`).
- **vs Fastify `5.12.10`:** **`+10.9%`** steady RPS on `/json` (`19,753` vs `17,819`), **`+10.8%`** on `/users/42`, **`+1.2%`** on `/large`, with **`2.4×` lower RSS** (`34.0 MB` vs `82.1 MB`) — even while Sadeh runs with `compress` + `X-Request-ID` enabled and Fastify/Express have neither.
- **vs Flask dev server:** `43.5×` steady RPS on `/json`.

## What We Tested & Reverted

- **`tokio::task::block_in_place`:** Tested and **reverted**. Under concurrent Python GIL contention on a 12-core laptop, `block_in_place` triggered Tokio scheduler handoffs and replacement thread spawning, causing Sadeh to drop behind Express (`7.8k` vs `10.4k`) and inflating RSS from `33.6 MB` to `46.7 MB`. Switching to direct single-GIL inline `Python::attach` immediately restored and improved Sadeh's lead.
- **Single-process Node.js load generator:** A single `loadgen.mjs` process capped out around `~9–10k RPS` when the laptop CPU clock dropped (throttling Sadeh, Express, and Fastify identically). Fanning out across 4 independent Node.js processes exposed the real server ceilings above.
- **Earlier idle-CPU single-client snapshot (for reference):** On an earlier run when the laptop was boosting higher, single-client `c=32` measured Sadeh `/json` = `26,214.5 RPS` (idle RSS `20.0 MB`), Express = `23,282.0 RPS`, Fastify = `23,168.2 RPS`, Starlette = `5,328.0 RPS`, FastAPI = `3,924.0 RPS`, Flask = `739.8 RPS`.

## Streaming Files & Large Uploads (Phase 3 Measurements)

| Workload | Size / Requests | Elapsed | Throughput | p50 / p95 / p99 | RSS Delta |
| --- | --- | ---: | ---: | --- | ---: |
| `static()` `/public/app.css` (Rust-only) | 10.2 KB × 10,000 (c=32) | 1.824s | **5,483.3 RPS** | 5.58 / 9.302 / 11.41 ms | **+0.00 MB** |
| `upload("blob")` streaming multipart | **50 MiB** (64 KiB chunks) | **0.092s** | **543.7 MB/s** | — | **+0.00 MB** |

## Honest Caveats

- Because sync handlers now execute directly via inline `Python::attach` for peak speed, avoid long blocking I/O inside `def` handlers under heavy load (use `async def` with async drivers/offloading for blocking work).
- Flask was measured using its built-in **Werkzeug threaded development server** (`app.run(threaded=True)`), not Gunicorn/Waitress.
- FastAPI and Starlette ran on **Uvicorn's default pure-Python `h11` parser and stdlib `asyncio` loop** (no `uvloop` on Windows).
- Express and Fastify ran without compression middleware, whereas Sadeh ran with `compress(gzip=True, brotli=True)` and `X-Request-ID` enabled.
- Absolute RPS varies heavily with laptop CPU power/thermal state; compare frameworks within the same run.
