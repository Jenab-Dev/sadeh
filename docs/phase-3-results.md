# Phase 3 Verification & Benchmark Results

Real measurements captured on this machine before moving to Phase 4 (Production Features: Security, Auth, Validation, Caching).

## Features Implemented & Verified

- **Streaming `CoreBody` & `HyperBody`** (`crates/sadeh-core/src/http/response.rs`):
  - `CoreBody::Empty`, `CoreBody::Full(Bytes)`, `CoreBody::File` (64 KiB async `tokio::fs::File` chunked streaming), and `CoreBody::Channel` (bounded `mpsc::channel(16)` backpressure for `res.stream(...)`).
- **Rust-native streaming multipart uploads** (`crates/sadeh-core/src/uploads.rs` + `crates/sadeh-py/src/upload.rs` + `python/sadeh/uploads/__init__.py`):
  - `upload(field, ...)`, `upload.multiple(field, max_files=...)`, `upload.fields([...])`.
  - Streams directly from Hyper `Incoming` through `multer 3.1` to temp files on disk (never buffering full files in Python or Rust RAM).
  - Enforces `max_size`, `max_total_size`, `max_files`, per-field `max_count`, `allowed_types` (exact or `type/*` wildcard), `allowed_extensions`, and `required`.
  - `filename="secure"` (default OS CSPRNG via `getrandom 0.4`), `filename="original"` (sanitized), or custom Python callable (still sanitized before saving).
  - Path-traversal, separator, control-char, null-byte, and Windows reserved device-name protection; cross-volume save fallback (`rename` → `copy` + `remove_file`).
  - RAII `TempFileGuard` automatically deletes unsaved or failed partial temp files.
  - `UploadedFile` API: `field_name`, `filename`, `original_filename`, `content_type`, `size`, `extension`, `path`, `url`, `saved`, `await file.save(...)`, `await file.delete()`.
  - `StorageAdapter` protocol + built-in `LocalStorage` (zero mandatory cloud dependencies).
- **Rust-native static file serving & file response APIs** (`crates/sadeh-core/src/static_files.rs` + `python/sadeh/static.py`):
  - `app.use("/public", static("public/", ...))` running in `PreRoute` in Rust with zero Python boundary crossing.
  - MIME detection (`mime_guess 2`), `ETag`, `Last-Modified`, conditional `304 Not Modified`, `Cache-Control`, single-range `Range` (`206 Partial Content` / `416 Range Not Satisfiable`), `HEAD` stripping preserving `Content-Length`, directory index, dotfile policy (`deny`/`ignore`/`allow`), and strict traversal/encoded-separator/symlink-escape guards.
  - `res.send_file(...)`, `res.download(..., filename=...)` (CRLF/quote-safe `Content-Disposition: attachment`), and `res.stream(iterable)`.

## Test Results

- `cargo test -p sadeh-core`: **21 passed, 0 failed** (`0.01s`, 0 warnings).
- `maturin develop --release`: rebuilt and installed `sadeh-0.1.0-cp314-cp314-win_amd64.whl` cleanly.
- `python -m unittest discover -s tests/python -v`: **15 passed, 1 expected skip** (`1.593s`), including 5 MiB SHA-256 streaming upload integrity check, temp-file cleanup on both unsaved and rejected oversized uploads, traversal/dotfile blocking, conditional `304`, `Range` `206`/`416`, `HEAD`, `send_file`, `download`, and `res.stream`.

## Real Measurements (Windows 11, CPython 3.14.3, Release Build)

| Workload | Size / Requests | Elapsed (s) | Throughput | p50 / p95 / p99 | Errors |
| --- | --- | ---: | ---: | --- | ---: |
| `static()` `/public/app.css` (Rust-only) | 10.2 KB × 10,000 (c=32) | 1.824 | **5,483.3 RPS** | 5.58 / 9.302 / 11.41 ms | 0 |
| `upload("blob")` streaming multipart | **50 MiB** (64 KiB chunks) | **0.092** | **543.7 MB/s** | — | 0 |

- Server process `WorkingSet64` (RSS) before tests: **`5.70 MB`**
- After 10,000 static requests: **`5.70 MB`**
- After 50 MiB streaming multipart upload: **`5.70 MB`** (**+0.00 MB growth**)

## Honest Scope Notes

- `allowed_types` validates the multipart part's declared `Content-Type` header (client-controllable); pair with `allowed_extensions` and content/magic-byte inspection for untrusted user uploads.
- `res.stream()` currently accepts sync iterables/generators (`bytes`/`bytearray`/`str` chunks); async-generator streaming can be added if needed.
- Multi-range HTTP `Range` headers (`bytes=0-1, 4-5`) return `416` in Phase 3; single ranges are fully supported.
