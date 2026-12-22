"""Stress, soak, timeout defense, malformed-input fuzzing, and WS leak tests."""

from __future__ import annotations

import base64
import concurrent.futures
import http.client
import os
import re
import socket
import struct
import threading
import time
import unittest

from sadeh import App
from sadeh.uploads import upload


def _ws_open(host: str, port: int, path: str) -> tuple[socket.socket, bytes]:
    sock = socket.create_connection((host, port), timeout=5)
    key = base64.b64encode(os.urandom(16)).decode("ascii")
    raw = (
        f"GET {path} HTTP/1.1\r\n"
        f"Host: {host}:{port}\r\n"
        "Upgrade: websocket\r\n"
        "Connection: Upgrade\r\n"
        f"Sec-WebSocket-Key: {key}\r\n"
        "Sec-WebSocket-Version: 13\r\n\r\n"
    ).encode("ascii")
    sock.sendall(raw)
    buf = b""
    while b"\r\n\r\n" not in buf:
        chunk = sock.recv(4096)
        if not chunk:
            raise RuntimeError("socket closed during WS upgrade")
        buf += chunk
    head, rest = buf.split(b"\r\n\r\n", 1)
    if not head.startswith(b"HTTP/1.1 101"):
        sock.close()
        raise RuntimeError(f"WS upgrade failed: {head!r}")
    return sock, rest


def _ws_send_text(sock: socket.socket, text: str) -> None:
    payload = text.encode("utf-8")
    mask = os.urandom(4)
    header = bytearray([0x81])
    if len(payload) < 126:
        header.append(0x80 | len(payload))
    else:
        header.append(0x80 | 126)
        header.extend(struct.pack("!H", len(payload)))
    header.extend(mask)
    header.extend(bytes(b ^ mask[i % 4] for i, b in enumerate(payload)))
    sock.sendall(header)


def _ws_close(sock: socket.socket) -> None:
    mask = os.urandom(4)
    payload = struct.pack("!H", 1000)
    frame = bytes([0x88, 0x80 | len(payload)]) + mask + bytes(
        b ^ mask[i % 4] for i, b in enumerate(payload)
    )
    try:
        sock.sendall(frame)
    except OSError:
        pass
    sock.close()


def _parse_metric(text: str, name: str) -> float:
    for line in text.splitlines():
        if line.startswith(name + " "):
            return float(line.split()[1])
    return 0.0


class StressSoakTests(unittest.TestCase):
    def test_high_concurrency_slowloris_fuzz_and_ws_storm(self) -> None:
        app = App(
            max_connections=256,
            header_read_timeout=0.5,
            request_timeout=2.0,
            max_body_bytes=64 * 1024,
        )
        app.enable_metrics("/metrics")

        def ping(req, res):
            res.json({"ok": True})

        async def upload_sink(req, res):
            res.json({"ok": bool(req.file)})

        async def ws_room(ws):
            ws.join("storm")
            try:
                while True:
                    msg = await ws.receive_text()
                    if msg is None:
                        break
                    ws.broadcast(msg, room="storm")
            finally:
                ws.leave("storm")

        app.get("/ping", ping)
        app.post("/upload", upload("file", max_size="16KB"), upload_sink)
        app.websocket("/ws/storm", ws_room)

        handle = app.start(port=0, host="127.0.0.1")
        try:
            # 1. High-concurrency burst: 2,000 requests across 64 concurrent workers
            total_reqs = 2000
            workers = 64
            per_worker = total_reqs // workers
            errors: list[str] = []
            lock = threading.Lock()

            def _burst(count: int) -> None:
                conn = http.client.HTTPConnection(handle.host, handle.port, timeout=5)
                try:
                    for _ in range(count):
                        conn.request("GET", "/ping")
                        resp = conn.getresponse()
                        body = resp.read()
                        if resp.status != 200 or body != b'{"ok":true}':
                            with lock:
                                errors.append(f"status={resp.status} body={body!r}")
                except Exception as exc:
                    with lock:
                        errors.append(repr(exc))
                finally:
                    conn.close()

            with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
                futs = [pool.submit(_burst, per_worker + (1 if i < total_reqs % workers else 0)) for i in range(workers)]
                for f in futs:
                    f.result()
            self.assertEqual(errors, [], f"burst errors: {errors[:5]}")

            # 2. Slowloris / partial-header timeout defense
            slow_socks = []
            for _ in range(8):
                s = socket.create_connection((handle.host, handle.port), timeout=2)
                s.sendall(b"GET /ping HTTP/1.1\r\nHost: localhost\r\n")
                slow_socks.append(s)

            # Healthy request succeeds immediately while slow clients sit open
            c_ok = http.client.HTTPConnection(handle.host, handle.port, timeout=2)
            c_ok.request("GET", "/ping")
            self.assertEqual(c_ok.getresponse().status, 200)
            c_ok.close()

            # After header_read_timeout (0.5s), server must drop incomplete slowloris sockets
            time.sleep(0.9)
            closed_count = 0
            for s in slow_socks:
                s.settimeout(0.5)
                try:
                    data = s.recv(1024)
                    if data == b"" or b"408" in data:
                        closed_count += 1
                except (ConnectionResetError, BrokenPipeError, OSError):
                    closed_count += 1
                finally:
                    s.close()
            self.assertGreaterEqual(closed_count, 6, f"expected slowloris sockets dropped, got {closed_count}/8")

            # 3. Malformed HTTP, corrupt multipart upload, and invalid WS upgrade fuzzing
            fuzz_payloads = [
                b"GARBAGE\r\n\r\n",
                b"GET /../../../etc/passwd HTTP/1.1\r\nHost: x\r\n\r\n",
                b"POST /upload HTTP/1.1\r\nHost: x\r\nContent-Type: multipart/form-data; boundary=abc\r\nContent-Length: 20\r\n\r\n--abc\r\nbad-no-end",
                b"GET /ws/storm HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: not-valid\r\nSec-WebSocket-Version: 99\r\n\r\n",
                b"GET /ping HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\nZZZ\r\nboom\r\n",
            ]
            for raw in fuzz_payloads:
                s = socket.create_connection((handle.host, handle.port), timeout=2)
                try:
                    s.sendall(raw)
                    _ = s.recv(1024)
                except OSError:
                    pass
                finally:
                    s.close()

            # Server remains healthy after fuzzing
            c_after = http.client.HTTPConnection(handle.host, handle.port, timeout=2)
            c_after.request("GET", "/ping")
            r_after = c_after.getresponse()
            self.assertEqual(r_after.status, 200)
            r_after.read()
            c_after.close()

            # 4. Concurrent 20-client WebSocket room storm (graceful close + abrupt drops)
            ws_clients = []
            for idx in range(20):
                ws_sock, _ = _ws_open(handle.host, handle.port, "/ws/storm")
                ws_clients.append((idx, ws_sock))

            for idx, ws_sock in ws_clients:
                _ws_send_text(ws_sock, f"hello-{idx}")

            # Mix clean close frames and abrupt TCP drops
            for idx, ws_sock in ws_clients:
                if idx % 2 == 0:
                    _ws_close(ws_sock)
                else:
                    ws_sock.close()

            # Poll /metrics until Rust WS hub drops every connection back to 0
            deadline = time.monotonic() + 3.0
            active = -1.0
            while time.monotonic() < deadline:
                cm = http.client.HTTPConnection(handle.host, handle.port, timeout=2)
                cm.request("GET", "/metrics")
                rm = cm.getresponse()
                m_text = rm.read().decode("utf-8")
                cm.close()
                active = _parse_metric(m_text, "sadeh_websocket_connections_active")
                if active == 0.0:
                    break
                time.sleep(0.05)

            self.assertEqual(active, 0.0, f"leaked active WS connections: {active}")
        finally:
            handle.shutdown()


if __name__ == "__main__":
    unittest.main()
