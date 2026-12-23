<p align="center">
  <img src="https://raw.githubusercontent.com/Jenab-Dev/sadeh/main/assets/sadeh-icon.svg" alt="Sadeh logo" width="120" height="120" />
</p>

<h1 align="center">Sadeh</h1>

<p align="center">
  <strong>The simplicity of Python. The freedom of Express. The speed of Rust.</strong>
</p>

<p align="center">
  <a href="https://pypi.org/project/sadeh/"><img src="https://img.shields.io/pypi/v/sadeh?color=black&label=PyPI" alt="PyPI version" /></a>
  <a href="https://pypi.org/project/sadeh/"><img src="https://img.shields.io/pypi/pyversions/sadeh?color=black&label=Python" alt="Python versions" /></a>
  <a href="https://github.com/Jenab-Dev/sadeh/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-MIT-black" alt="MIT License" /></a>
  <a href="https://github.com/Jenab-Dev/sadeh/actions/workflows/release.yml"><img src="https://img.shields.io/github/actions/workflow/status/Jenab-Dev/sadeh/release.yml?color=black&label=Build" alt="Build status" /></a>
</p>

<p align="center">
  <a href="#quick-start">Quick Start</a> &bull;
  <a href="#benchmarks">Benchmarks</a> &bull;
  <a href="#file-uploads--websockets">Uploads & WebSockets</a> &bull;
  <a href="https://github.com/Jenab-Dev/sadeh/blob/main/docs/api-reference.md">API Reference</a> &bull;
  <a href="https://github.com/Jenab-Dev/sadeh/blob/main/docs/security.md">Security</a>
</p>

---

**Sadeh** is a production-ready Python backend framework powered by a Rust-native HTTP core (`Hyper 1.x` + `Tokio` + `PyO3`). It gives you the clean, decorator-free ergonomics of **Express.js** with the performance and memory efficiency of **Rust** — and **zero mandatory Python runtime dependencies**.

```bash
pip install sadeh
```

*Prebuilt wheels for Windows, Linux, and macOS (Python 3.10–3.14). No Rust compiler required.*

---

## Why Sadeh?

- **Zero Decorators. Zero Boilerplate.** Plain Express-style `app.get(...)`, `app.post(...)`, `app.use(...)`, and `app.websocket(...)` calls. No forced classes, no dependency injection mazes.
- **Rust Where It Counts.** HTTP/1.1 & HTTP/2, trie routing, middleware (`cors`, `json_parser`, `urlencoded`, `logger`, `security_headers`, `rate_limit`, `compress` Brotli/gzip, `ip_filter`, `body_limit`, `static`), streaming `multer` uploads, Argon2id/JWT/HMAC crypto, WebSocket hub, and Prometheus `/metrics` all execute natively in Rust.
- **Blazingly Fast, Tiny Footprint.** **~10× faster than FastAPI**, **~7.5× faster than Starlette**, **~2.1× faster than Express 5**, and **faster than Fastify 5** on our benchmark suite — using **2–3× less RAM**.
- **Built-In Streaming Uploads.** Stream multi-gigabyte files directly to disk with CSPRNG filenames, MIME/extension validation, and automatic temp-file cleanup. Zero extra libraries.
- **Full IDE Autocomplete.** Ships with `.pyi` type stubs and typed exports (`Request`, `Response`, `UploadedFile`, `WebSocket`) for crisp VS Code / Pylance IntelliSense.
- **Great Dev Experience.** Built-in auto-reload (`app.listen(3000, reload=True)`), OpenAPI 3.1 generation, clear error handling, and clean console output.

---

## Quick Start

```python
from sadeh import App, Request, Response, Router
from sadeh.middleware import cors, json_parser, logger, rate_limit, security_headers

app = App()

app.use(security_headers())
app.use(cors())
app.use(json_parser(limit="10MB"))
app.use(rate_limit(max_requests=100, window="1m"))
app.use(logger(format="dev"))
app.enable_metrics("/metrics")

def home(req: Request, res: Response):
    res.send("Hello, World! Sadeh is running.")

def get_user(req: Request, res: Response):
    res.json({"id": req.params["id"], "query": req.query})

def create_user(req: Request, res: Response):
    res.status(201).json({"created": True, "data": req.body})

api = Router()
api.get("/users/:id", get_user)
api.post("/users", create_user)

app.get("/", home)
app.use("/api", api)

if __name__ == "__main__":
    app.listen(3000, reload=True)
```

---

## File Uploads & WebSockets

No decorators. No complicated multipart parsers.

```python
from sadeh import App, Request, Response, WebSocket, static
from sadeh.uploads import upload

app = App()
app.use("/files", static("uploads/"))

async def upload_image(req: Request, res: Response):
    image = req.file
    await image.save("uploads/")
    res.status(201).json({
        "filename": image.filename,
        "size": image.size,
        "url": f"/files/{image.filename}",
    })

async def chat(ws: WebSocket):
    ws.join("general")
    await ws.send_json({"message": "Connected"})
    while True:
        msg = await ws.receive_json()
        if msg is None:
            break
        ws.broadcast_json(msg, room="general")

app.post(
    "/upload",
    upload("image", max_size="10MB", allowed_types=["image/*"]),
    upload_image,
)
app.websocket("/ws", chat)
```

---

## Benchmarks

Measured with **4 external Node.js load-generator processes** (`64` concurrent keep-alive connections, Windows 11, 12 logical CPUs, CPython `3.14.3`, Node.js `v24.15.0`, single server process).

| Framework | `/json` RPS | `/users/42` RPS | `/large` RPS | `/large` Compressed | Post-load RSS |
| --- | ---: | ---: | ---: | ---: | ---: |
| **Sadeh** *(Rust Hyper + `mimalloc`, `compress` on)* | **19,753** | **18,911** | **17,213** | **15,091** (`gzip`, 86 B) / 10,531 (`br`, 55 B) | **34.0 MB** |
| Fastify `5.12.10` *(no compression)* | 17,819 | 17,070 | 17,011 | — | 82.1 MB |
| Express.js `5.3.0` *(no compression)* | 9,400 | 9,591 | 9,029 | — | 79.6 MB |
| Starlette `1.11.2` + Uvicorn `0.58.0` | 2,641 | 2,494 | 2,383 | 1,814 (`gzip`, 82 B) | 53.4 MB |
| FastAPI `0.168.4` + Uvicorn `0.58.0` | 1,994 | 1,745 | 1,361 | 1,418 (`gzip`, 82 B) | 65.9 MB |
| Flask `3.1.3` *(Werkzeug dev server)* | 455 | 471 | 441 | — | 42.5 MB |

- **9.9× faster** than FastAPI on `/json` (`10.6×` on gzipped `/large`) with **1.9× less RAM**.
- **7.5× faster** than Starlette on `/json` (`8.3×` on gzipped `/large`).
- **2.1× faster** than Express.js 5 on `/json` with **2.3× less RAM**.
- **+10.9% faster** than Fastify 5 on `/json` with **2.4× less RAM** — even with compression and `X-Request-ID` enabled.
- **543.7 MB/s** streaming 50 MiB multipart uploads with **+0.00 MB** RSS growth.
- Earlier idle-CPU single-client peak reached **26,214 RPS** (`20.0 MB` idle RSS).

*Honest caveats:* Flask used Werkzeug's dev server; FastAPI/Starlette used Uvicorn's default pure-Python `h11` loop (no `uvloop` on Windows); Express/Fastify ran without compression middleware. See full methodology and wall-RPS data in [Benchmarks](https://github.com/Jenab-Dev/sadeh/blob/main/docs/benchmarks.md).

---

## Optional Integrations

Core Sadeh requires **zero** third-party Python packages. Install extras only when you need them:

| Extra | Command | Includes |
| --- | --- | --- |
| Amazon S3 / R2 / MinIO | `pip install "sadeh[s3]"` | `sadeh.uploads.s3.S3Storage` |
| Cloudinary | `pip install "sadeh[cloudinary]"` | `sadeh.uploads.cloudinary.CloudinaryStorage` |
| Redis | `pip install "sadeh[redis]"` | `RedisCache`, `RedisSessionStore`, `RedisJobQueue` |
| All extras | `pip install "sadeh[all]"` | S3 + Cloudinary + Redis |

*(Durable single-node `SQLiteDatabase` and `SQLiteJobQueue` use Python's stdlib `sqlite3` — no extra install needed.)*

---

## Documentation

- [Getting Started](https://github.com/Jenab-Dev/sadeh/blob/main/docs/getting-started.md)
- [API Reference](https://github.com/Jenab-Dev/sadeh/blob/main/docs/api-reference.md)
- [Architecture](https://github.com/Jenab-Dev/sadeh/blob/main/docs/architecture.md)
- [Security Guide](https://github.com/Jenab-Dev/sadeh/blob/main/docs/security.md)
- [Deployment & Operations](https://github.com/Jenab-Dev/sadeh/blob/main/docs/deployment.md)
- [Database Integrations](https://github.com/Jenab-Dev/sadeh/blob/main/docs/database-integrations.md)
- [Benchmarks](https://github.com/Jenab-Dev/sadeh/blob/main/docs/benchmarks.md)
- [Examples](https://github.com/Jenab-Dev/sadeh/tree/main/examples)

---

## License

MIT &copy; [Jenab-Dev](https://github.com/Jenab-Dev/sadeh)
