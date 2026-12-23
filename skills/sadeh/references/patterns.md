# Sadeh `v0.1.3` — Production Patterns

## 1. Custom Python Onion Middleware (No Decorators)
```python
import time
from sadeh import Request, Response, NextFunc

async def timing(req: Request, res: Response, next: NextFunc):
    t0 = time.perf_counter()
    await next()
    elapsed_ms = (time.perf_counter() - t0) * 1000
    print(f"{req.method} {req.path} -> {elapsed_ms:.2f}ms")

app.use("/api", timing)
```

## 2. Streaming Upload + Static Serving + Safe Auth WebSocket
```python
from sadeh import App, Request, Response, WebSocket, static
from sadeh.auth import AuthError, jwt
from sadeh.uploads import upload

app = App()
app.use("/files", static("uploads", index=None))

async def upload_avatar(req: Request, res: Response):
    f = req.file
    if f is None:
        return res.status(400).json({"error": "Missing file field 'avatar'"})
    await f.save("uploads/")
    res.status(201).json({"filename": f.filename, "size": f.size, "url": f.url})

def ws_auth(req: Request):
    token = req.query.get("token")
    if not token:
        return None  # Rejects handshake with HTTP 401 before upgrade
    try:
        return jwt.verify(token)
    except AuthError:
        return None

async def room_chat(ws: WebSocket):
    room = ws.params["room"]
    ws.join(room)
    try:
        while True:
            text = await ws.receive_text()
            if text is None:
                break
            ws.broadcast_json({"user": ws.user, "text": text}, room=room)
    finally:
        ws.leave(room)

app.post(
    "/avatar",
    upload("avatar", max_size="5MB", allowed_types=["image/png", "image/jpeg", "image/webp"]),
    upload_avatar,
)
app.websocket("/ws/:room", room_chat, auth=ws_auth)
```

## 3. Async SSE Streaming (`res.stream`)
```python
import asyncio
from sadeh import Request, Response

async def events(req: Request, res: Response):
    async def generate():
        for i in range(5):
            yield f"data: tick-{i}\n\n"
            await asyncio.sleep(0.5)

    res.stream(generate(), content_type="text/event-stream; charset=utf-8")
```

## 4. Validation + Custom Error Handler + SQLite
```python
from sadeh import App, Request, Response
from sadeh.db import SQLiteDatabase
from sadeh.validation import Schema, ValidationError, fields

db = SQLiteDatabase("app.db")
user_schema = Schema({
    "name": fields.string(required=True, min_length=2, trim=True),
    "email": fields.email(required=True),
    "age": fields.integer(min=18),
})

app = App()
app.on_shutdown(db.close)

def handle_error(err: BaseException, req: Request, res: Response):
    if isinstance(err, ValidationError):
        return res.status(400).json(err.to_dict())
    res.status(500).json({"error": "Internal Server Error", "request_id": req.request_id})

app.on_error(handle_error)

def create_user(req: Request, res: Response):
    data = user_schema.validate(req.body)
    db.execute("INSERT INTO users (name, email) VALUES (?, ?)", (data["name"], data["email"]))
    res.status(201).json(data)

app.post("/users", create_user)
```

## 5. Durable Single-Node Job Queue (SQLite WAL)
```python
from sadeh.jobs.sqlite_queue import SQLiteJobQueue

queue = SQLiteJobQueue("jobs.db")
job_id = queue.enqueue_sync("send_welcome", ("user@example.com",), {"tier": "pro"}, max_retries=3)
job = queue.claim_sync(lease_seconds=30.0)
if job:
    try:
        # perform work...
        queue.ack_sync(job["id"])
    except Exception as exc:
        queue.retry_sync(job["id"], error=str(exc), backoff_seconds=5.0)
```
