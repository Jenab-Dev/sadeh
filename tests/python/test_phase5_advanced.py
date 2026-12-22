"""Phase 5 tests: WebSockets (rooms, broadcast, auth), Prometheus metrics, jobs, SQLite, OpenAPI 3.1, plugins, and lifecycle hooks."""

from __future__ import annotations

import asyncio
import base64
import hashlib
import http.client
import json
import os
import pathlib
import socket
import struct
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2] / "python"))

try:
    from sadeh import _core as _HAS_CORE  # noqa: F401
except ImportError:
    _HAS_CORE = None

from sadeh import App, Router
from sadeh.db import SQLiteDatabase
from sadeh.jobs import InMemoryJobRunner, task
from sadeh.openapi import generate_openapi
from sadeh.validation import Schema, fields


def _ws_connect(port: int, path: str) -> socket.socket:
    """Minimal stdlib RFC 6455 client handshake (zero external test dependencies)."""
    sock = socket.create_connection(("127.0.0.1", port), timeout=5)
    key = base64.b64encode(os.urandom(16)).decode("ascii")
    req = (
        f"GET {path} HTTP/1.1\r\n"
        f"Host: 127.0.0.1:{port}\r\n"
        f"Upgrade: websocket\r\n"
        f"Connection: Upgrade\r\n"
        f"Sec-WebSocket-Key: {key}\r\n"
        f"Sec-WebSocket-Version: 13\r\n\r\n"
    )
    sock.sendall(req.encode("ascii"))
    buf = b""
    while b"\r\n\r\n" not in buf:
        chunk = sock.recv(4096)
        if not chunk:
            raise ConnectionError("WebSocket handshake failed: EOF")
        buf += chunk
    header_text = buf.split(b"\r\n\r\n", 1)[0].decode("ascii")
    if "101 Switching Protocols" not in header_text:
        raise AssertionError(f"Expected 101 handshake, got:\n{header_text}")
    expected_accept = base64.b64encode(
        hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode("ascii")).digest()
    ).decode("ascii")
    if expected_accept not in header_text:
        raise AssertionError("Invalid Sec-WebSocket-Accept header")
    return sock


def _ws_send_text(sock: socket.socket, text: str) -> None:
    payload = text.encode("utf-8")
    mask = os.urandom(4)
    header = bytearray([0x81])
    n = len(payload)
    if n < 126:
        header.append(0x80 | n)
    elif n < 65536:
        header.append(0x80 | 126)
        header.extend(struct.pack("!H", n))
    else:
        header.append(0x80 | 127)
        header.extend(struct.pack("!Q", n))
    header.extend(mask)
    masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
    sock.sendall(bytes(header) + masked)


def _ws_recv_frame(sock: socket.socket) -> tuple[int, bytes]:
    def _exact(n: int) -> bytes:
        out = bytearray()
        while len(out) < n:
            chunk = sock.recv(n - len(out))
            if not chunk:
                raise ConnectionError("EOF reading WS frame")
            out.extend(chunk)
        return bytes(out)

    b0, b1 = _exact(2)
    opcode = b0 & 0x0F
    length = b1 & 0x7F
    if length == 126:
        length = struct.unpack("!H", _exact(2))[0]
    elif length == 127:
        length = struct.unpack("!Q", _exact(8))[0]
    masked = bool(b1 & 0x80)
    mask_key = _exact(4) if masked else b""
    data = _exact(length)
    if masked:
        data = bytes(b ^ mask_key[i % 4] for i, b in enumerate(data))
    return opcode, data


class TestPhase5PurePythonFeatures(unittest.TestCase):
    def test_in_memory_jobs_delay_retry_and_failure(self) -> None:
        async def _run() -> None:
            runner = InMemoryJobRunner(concurrency=2)
            attempts = {"flaky": 0}
            failed_seen: list[str] = []

            async def flaky(val: int) -> int:
                attempts["flaky"] += 1
                if attempts["flaky"] < 2:
                    raise RuntimeError("transient")
                return val * 10

            async def always_fail() -> None:
                raise ValueError("perm")

            flaky_task = task(flaky, retries=2, retry_delay=0.01, runner=runner)
            fail_task = task(
                always_fail,
                retries=1,
                retry_delay=0.01,
                on_failure=lambda job, exc: failed_seen.append(f"{job.name}:{type(exc).__name__}"),
                runner=runner,
            )

            j1 = await flaky_task.delay(4, delay=0.01)
            j2 = await fail_task.delay()
            await j1.wait(timeout=3)
            await j2.wait(timeout=3)

            self.assertEqual(j1.status, "completed")
            self.assertEqual(j1.result, 40)
            self.assertEqual(j1.attempts, 2)
            self.assertEqual(j2.status, "failed")
            self.assertEqual(j2.attempts, 2)
            self.assertEqual(failed_seen, ["always_fail:ValueError"])
            runner.clear_history()
            self.assertEqual(runner.jobs, {})

        asyncio.run(_run())

    def test_sqlite_helper_parameterized_and_rollback(self) -> None:
        db = SQLiteDatabase(":memory:")
        try:
            db.execute("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL)")
            db.execute("INSERT INTO items (name) VALUES (?)", ("alpha",))
            row = db.fetch_one("SELECT name FROM items WHERE name = ?", ("alpha",))
            self.assertEqual(row, {"name": "alpha"})

            with self.assertRaises(RuntimeError):
                with db.transaction() as cur:
                    cur.execute("INSERT INTO items (name) VALUES (?)", ("rolled-back",))
                    raise RuntimeError("abort")

            rows = db.fetch_all("SELECT name FROM items")
            self.assertEqual(rows, [{"name": "alpha"}])
        finally:
            db.close()

    def test_openapi_31_and_plugin_registration(self) -> None:
        user_schema = Schema(
            {"name": fields.string(required=True, min_length=2), "email": fields.email(required=True)}
        )

        def users_plugin(app: App, *, prefix: str) -> None:
            r = Router()
            r.post(
                "/",
                lambda req, res: res.status(201).json(req.body),
                summary="Create user",
                tags=["users"],
                request_schema=user_schema,
                responses={"201": {"description": "Created"}},
            )
            r.get("/:id", lambda req, res: res.json({"id": req.params["id"]}), summary="Get user")
            app.use(prefix, r)

        app = App().register(users_plugin, prefix="/api/users")
        spec = generate_openapi(app, title="Demo", version="2.0.0")
        self.assertEqual(spec["openapi"], "3.1.0")
        self.assertIn("/api/users/{id}", spec["paths"])
        post_op = spec["paths"]["/api/users"]["post"]
        self.assertEqual(post_op["summary"], "Create user")
        req_schema = post_op["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(req_schema["required"], ["name", "email"])
        self.assertEqual(req_schema["properties"]["email"]["format"], "email")


@unittest.skipIf(_HAS_CORE is None, "sadeh._core not compiled yet")
class TestPhase5HttpWsAndMetrics(unittest.TestCase):
    def setUp(self) -> None:
        self.handles = []

    def tearDown(self) -> None:
        for handle in reversed(self.handles):
            handle.shutdown()

    def test_websocket_rooms_broadcast_auth_metrics_openapi_and_lifecycle(self) -> None:
        events: list[str] = []
        app = App(ws_heartbeat_interval=15.0)
        app.enable_metrics("/metrics")
        app.enable_openapi("/openapi.json", title="Sadeh WS Demo", version="0.5.0")
        app.on_startup(lambda: events.append("startup"))
        app.on_shutdown(lambda: events.append("shutdown"))

        def ping(req, res):
            res.json({"pong": True})

        async def room_ws(ws):
            room = ws.params["room"]
            ws.join(room)
            await ws.send_json({"joined": room, "id": ws.id})
            while True:
                msg = await ws.receive_json()
                if msg is None:
                    break
                ws.broadcast_json({"from": ws.id, "msg": msg["msg"]}, room=room)

        def ws_auth(req):
            return {"name": "alice"} if req.query.get("token") == "ok" else None

        async def protected_ws(ws):
            await ws.send_json({"user": ws.user})
            await ws.close(1000, "done")

        app.get("/ping", ping, summary="Health ping")
        app.websocket("/ws/rooms/:room", room_ws)
        app.websocket("/ws/auth", protected_ws, auth=ws_auth)

        server = app.start(port=0, host="127.0.0.1")
        self.handles.append(server)
        self.assertEqual(events, ["startup"])

        # WebSocket room join & Rust-native broadcast between 2 live clients
        c1 = _ws_connect(server.port, "/ws/rooms/general")
        c2 = _ws_connect(server.port, "/ws/rooms/general")
        try:
            op1, j1 = _ws_recv_frame(c1)
            op2, j2 = _ws_recv_frame(c2)
            self.assertEqual(op1, 0x1)
            self.assertEqual(op2, 0x1)
            id1 = json.loads(j1)["id"]
            self.assertEqual(json.loads(j2)["joined"], "general")

            _ws_send_text(c1, json.dumps({"msg": "hello-room"}))
            _, b1 = _ws_recv_frame(c1)
            _, b2 = _ws_recv_frame(c2)
            self.assertEqual(json.loads(b1), {"from": id1, "msg": "hello-room"})
            self.assertEqual(json.loads(b2), {"from": id1, "msg": "hello-room"})
        finally:
            c1.close()
            c2.close()

        # WebSocket auth failure rejects pre-handshake with HTTP 401; valid token passes user
        bad_sock = socket.create_connection(("127.0.0.1", server.port), timeout=5)
        try:
            key = base64.b64encode(os.urandom(16)).decode("ascii")
            bad_sock.sendall(
                (
                    f"GET /ws/auth?token=nope HTTP/1.1\r\n"
                    f"Host: 127.0.0.1:{server.port}\r\n"
                    "Upgrade: websocket\r\n"
                    "Connection: Upgrade\r\n"
                    f"Sec-WebSocket-Key: {key}\r\n"
                    "Sec-WebSocket-Version: 13\r\n\r\n"
                ).encode("ascii")
            )
            bad_resp = bad_sock.recv(4096).decode("latin-1")
            self.assertTrue(bad_resp.startswith("HTTP/1.1 401"), bad_resp)
        finally:
            bad_sock.close()

        good = _ws_connect(server.port, "/ws/auth?token=ok")
        try:
            op, payload = _ws_recv_frame(good)
            self.assertEqual(op, 0x1)
            self.assertEqual(json.loads(payload), {"user": {"name": "alice"}})
        finally:
            good.close()

        # Hit /ping, /openapi.json, then inspect Rust-native /metrics
        conn = http.client.HTTPConnection("127.0.0.1", server.port, timeout=5)
        try:
            conn.request("GET", "/ping")
            r = conn.getresponse()
            r.read()
            self.assertEqual(r.status, 200)

            conn.request("GET", "/openapi.json")
            r = conn.getresponse()
            spec = json.loads(r.read())
            self.assertEqual(r.status, 200)
            self.assertEqual(spec["info"]["title"], "Sadeh WS Demo")
            self.assertIn("/ping", spec["paths"])

            conn.request("GET", "/metrics")
            r = conn.getresponse()
            metrics_text = r.read().decode("utf-8")
            self.assertEqual(r.status, 200)
            self.assertIn("sadeh_requests_total", metrics_text)
            self.assertIn("sadeh_websocket_connections_total", metrics_text)
            self.assertIn("sadeh_request_duration_ms_bucket", metrics_text)
        finally:
            conn.close()

        server.shutdown()
        self.handles.pop()
        self.assertEqual(events, ["startup", "shutdown"])


if __name__ == "__main__":
    unittest.main()
