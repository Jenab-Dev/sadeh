# Sadeh

**Simple to Build. Powerful to Run.**

Sadeh (`v0.1.0`) is an Express.js-style Python backend framework powered by a runtime-agnostic Rust-native core (`sadeh-core` + PyO3 `sadeh._core`).

- **No decorators** in the public API.
- **No mandatory class-based controllers.**
- **Zero runtime Python dependencies** for core usage when installed from a prebuilt wheel.
- **Rust-native hot paths:** HTTP/1.1 & HTTP/2 (`Hyper 1.x` + `Tokio`), trie routing, middleware (`cors`, `json_parser`, `urlencoded`, `logger`, `security_headers`, `rate_limit`, `compress`, `ip_filter`, `body_limit`, `static`), streaming `multer` multipart uploads, Argon2id/HS256 JWT/HMAC crypto, RFC 6455 WebSocket hub (`WsHub`), and atomic Prometheus `/metrics`.

## Quick Example

```python
from sadeh import App, Router, static, upload
from sadeh.middleware import cors, json_parser, logger, rate_limit, security_headers

app = App()

app.use(security_headers())
app.use(cors())
app.use(json_parser(limit="10MB"))
app.use(rate_limit(max_requests=100, window="1m"))
app.use(logger(format="dev"))
app.use("/public", static("public/"))
app.enable_metrics("/metrics")

def list_users(req, res):
    res.json([{"id": 1, "name": "Arshia"}])

def create_user(req, res):
    res.status(201).json({"message": "User created", "data": req.body})

async def upload_image(req, res):
    image = req.file
    await image.save("uploads/")
    res.json({"filename": image.filename, "size": image.size, "url": image.url})

async def chat_ws(ws):
    ws.join("general")
    await ws.send_json({"message": "Connected"})
    while True:
        msg = await ws.receive_json()
        if msg is None:
            break
        ws.broadcast_json(msg, room="general")

users = Router()
users.get("/", list_users)
users.post("/", create_user)

app.use("/api/users", users)
app.post("/upload", upload("image", max_size="10MB", allowed_types=["image/*"]), upload_image)
app.websocket("/ws", chat_ws)

if __name__ == "__main__":
    app.listen(3000)
```

## Measured Highlights (Windows 11, CPython 3.14.3, Node v24.15.0, 4-Client Load, Single Process)

- **19,753 steady RPS / 13,704 wall RPS** JSON hello world (`p50 = 3.02ms`, `34.0 MB` post-load RSS) — ahead of Fastify 5 (`17,819` steady, `82.1 MB`), Express 5 (`9,400` steady, `79.6 MB`), Starlette+Uvicorn (`2,641`, `53.4 MB`), FastAPI+Uvicorn (`1,994`, `65.9 MB`), and Flask dev server (`455`, `42.5 MB`)
- **15,091 steady RPS** with live Rust gzip (`1,991 B → 86 B`) and **10,531** with Brotli `br` (`55 B`); earlier idle-CPU single-client peak reached **26,214 RPS** (`20.0 MB` idle RSS)
- **543.7 MB/s** streaming 50 MiB multipart upload (`+0.00 MB` RSS growth)
- **33/33** Rust core tests passing (`0` warnings) & **30** Python tests passing (`29 ok, 1 expected skip`) including stress/slowloris/fuzz/WS-storm soak suite

See full methodology, real-world examples (`examples/`), optional adapters (`sadeh[s3]`, `sadeh[cloudinary]`, `sadeh[redis]`, stdlib `SQLiteJobQueue`), and honest caveats in [Benchmarks](docs/benchmarks.md).

## Documentation

- [Getting Started](docs/getting-started.md)
- [API Reference](docs/api-reference.md)
- [Architecture & Roadmap](docs/architecture.md)
- [Security Guide](docs/security.md)
- [Deployment & Operations](docs/deployment.md)
- [Database Integrations](docs/database-integrations.md)
- [Benchmarks](docs/benchmarks.md)
- [Build & Setup Guide](docs/phase-1-setup.md)
- Phase Reports: [Phase 1](docs/phase-1-results.md) · [Phase 2](docs/phase-2-results.md) · [Phase 3](docs/phase-3-results.md) · [Phase 4](docs/phase-4-results.md) · [Phase 5](docs/phase-5-results.md)
