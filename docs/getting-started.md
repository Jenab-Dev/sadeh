# Getting Started with Sadeh

Sadeh is an Express.js-style Python backend framework powered by a Rust-native HTTP core (`sadeh-core` + PyO3 `sadeh._core`).

- **No decorators** in the public API.
- **No mandatory class-based controllers.**
- **Zero runtime Python dependencies** for core usage when installed from a prebuilt wheel.

## Installation

### End Users (Prebuilt Wheels)

```bash
pip install sadeh
```

*(Once published to PyPI, end users will not need Rust installed.)*

### Building from Source (Development)

Requires **Rust >= 1.85**, a C linker (MinGW-w64 UCRT or MSVC on Windows; GCC/Clang on Linux/macOS), and **Python >= 3.10** with `maturin >= 1.9.4`:

```bash
python -m venv .venv
# Activate .venv, then:
pip install "maturin>=1.9.4,<2.0" pytest
maturin develop --release
```

See [Phase 1 Build & Setup Guide](phase-1-setup.md) for Windows custom-disk (`I:\dev`) setup.

## Your First API (Under 1 Minute)

```python
from sadeh import App, Router
from sadeh.middleware import cors, json_parser, logger

app = App()

app.use(cors())
app.use(json_parser(limit="10MB"))
app.use(logger(format="dev"))

def list_users(req, res):
    res.json([{"id": 1, "name": "Arshia"}])

def get_user(req, res):
    res.json({"id": req.params["id"], "query": req.query})

def create_user(req, res):
    res.status(201).json({"message": "User created", "data": req.body})

users = Router()
users.get("/", list_users)
users.get("/:id", get_user)
users.post("/", create_user)

app.use("/api/users", users)
app.listen(3000)
```

## Routing Patterns

Sadeh's Rust trie router uses deterministic Express priority:
1. Static segments (`/users/me`)
2. Parameter segments (`/users/:id`, optional `/archive/:year?`)
3. Wildcard catch-all (`/files/*filepath`)

All mounted routers flatten into one immutable `RouteTable` before the socket binds, so nesting routers carries zero runtime dispatch overhead. `HEAD` requests automatically fall back to `GET` while preserving `Content-Length` and stripping the body. Unmatched methods on existing paths return `405 Method Not Allowed` with an RFC-compliant `Allow` header.

## Request & Response

- **Request (lazy):** `req.method`, `req.path`, `req.url`, `req.ip`, `req.request_id`, `req.params`, `req.query`, `req.headers`, `req.get(name)`, `req.cookies`, `req.body`, `req.raw_body`, `req.file`, `req.files`, `req.user`.
- **Response (fluent chaining):** `res.status(code)`, `res.set(name, value)` / `res.header(name, value)`, `res.get(name)`, `res.send(data)`, `res.json(obj)`, `res.empty(status=204)`, `res.redirect(url, status=302)`, `res.cookie(...)`, `res.clear_cookie(...)`, `res.send_file(path)`, `res.download(path, filename=...)`, `res.stream(iterable)`.

Modifying or sending a response twice raises `ResponseAlreadySentError` (a subclass of `RuntimeError`). Invalid header names or CRLF characters raise `ValueError`.

## Error Handling

Register a global sync or async error handler:

```python
async def handle_error(err, req, res):
    res.status(500).json({"error": "Something went wrong", "request_id": req.request_id})

app.on_error(handle_error)
```

When no custom error handler is set, Sadeh logs the Python traceback to stderr and returns a generic `500` JSON response without exposing internal stack traces to clients.

## File Uploads

```python
from sadeh import App
from sadeh.uploads import upload

app = App()

async def upload_image(req, res):
    image = req.file
    await image.save("uploads/")
    res.json({"filename": image.filename, "size": image.size, "url": image.url})

app.post(
    "/upload",
    upload("image", max_size="10MB", allowed_types=["image/jpeg", "image/png", "image/webp"]),
    upload_image,
)
```

Streams directly to temp files on disk via Rust (`multer`) and deletes unsaved/failed temp files automatically via RAII guards.
