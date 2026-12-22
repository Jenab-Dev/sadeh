"""Real-world file uploads, static serving, async SSE streaming, and WebSocket room chat example.

Zero decorators — uses Sadeh's plain Express-style API.
"""

from __future__ import annotations

import asyncio
import os
from pathlib import Path

from sadeh import App, static
from sadeh.auth import AuthError, jwt
from sadeh.middleware import compress, security_headers
from sadeh.uploads import upload


def create_app(upload_dir: str | Path = "uploads_example") -> App:
    target_dir = Path(upload_dir)
    target_dir.mkdir(parents=True, exist_ok=True)

    app = App()
    app.use(security_headers())
    app.use(compress(min_size="1KB", brotli=True, gzip=True))
    app.use("/files", static(str(target_dir), index=None))
    app.enable_metrics("/metrics")

    async def upload_single(req, res):
        image = req.file
        if image is None:
            return res.status(400).json({"error": "Missing file field 'image'"})
        await image.save(str(target_dir))
        res.status(201).json(
            {
                "filename": image.filename,
                "original_filename": image.original_filename,
                "content_type": image.content_type,
                "size": image.size,
                "url": f"/files/{image.filename}",
            }
        )

    async def upload_gallery(req, res):
        saved = []
        for item in req.files.get("images", []):
            await item.save(str(target_dir))
            saved.append(
                {
                    "filename": item.filename,
                    "size": item.size,
                    "url": f"/files/{item.filename}",
                }
            )
        res.status(201).json({"count": len(saved), "files": saved})

    async def sse_clock(req, res):
        async def _events():
            for tick in range(5):
                yield f"data: tick-{tick}\n\n"
                await asyncio.sleep(0.2)

        res.stream(_events(), content_type="text/event-stream; charset=utf-8")

    # Pre-handshake HTTP 401 auth callback: runs BEFORE WebSocket 101 upgrade.
    def ws_auth(req):
        auth_header = req.get("Authorization") or ""
        token = auth_header[7:].strip() if auth_header.startswith("Bearer ") else req.query.get("token")
        if not token:
            return None
        try:
            claims = jwt.verify(token)
            return {"sub": claims.get("sub"), "name": claims.get("name", "guest")}
        except AuthError:
            return None

    async def chat_room(ws):
        room = ws.params["room"]
        ws.join(room)
        ws.broadcast_json({"event": "join", "user": ws.user}, room=room, exclude_self=True)
        try:
            while True:
                msg = await ws.receive_text()
                if msg is None:
                    break
                ws.broadcast_json(
                    {"event": "message", "user": ws.user, "text": msg},
                    room=room,
                )
        finally:
            ws.leave(room)
            ws.broadcast_json({"event": "leave", "user": ws.user}, room=room)

    app.post(
        "/upload",
        upload(
            "image",
            max_size="10MB",
            allowed_types=["image/png", "image/jpeg", "image/webp"],
            filename="secure",
        ),
        upload_single,
    )
    app.post(
        "/gallery",
        upload.multiple("images", max_files=10, max_size="5MB"),
        upload_gallery,
    )
    app.get("/events", sse_clock)
    app.websocket("/ws/:room", chat_room, auth=ws_auth)
    return app


if __name__ == "__main__":
    secret = os.environ.get("SADEH_JWT_SECRET") or "example-dev-secret-change-me-32bytes"
    jwt.configure(secret=secret)
    create_app().listen(port=int(os.environ.get("PORT", "3000")), host="127.0.0.1")
