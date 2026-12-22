"""End-to-end Phase 1 HTTP integration tests against the compiled Rust core (`sadeh._core`)."""

from __future__ import annotations

import asyncio
import http.client
import json
import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2] / "python"))

try:
    from sadeh import _core as _HAS_CORE  # noqa: F401
except ImportError:
    _HAS_CORE = None

from sadeh import App, ResponseAlreadySentError, Router


@unittest.skipIf(_HAS_CORE is None, "sadeh._core not compiled yet (run `maturin develop --release`)")
class TestPhase1Http(unittest.TestCase):
    def setUp(self) -> None:
        self.handles = []

    def tearDown(self) -> None:
        for handle in reversed(self.handles):
            handle.shutdown()

    def _start(self, app: App):
        handle = app.start(port=0, host="127.0.0.1")
        self.handles.append(handle)
        return handle

    def _request(
        self,
        port: int,
        method: str,
        path: str,
        body: bytes | None = None,
        headers: dict[str, str] | None = None,
    ) -> tuple[int, dict[str, str], bytes]:
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
        try:
            conn.request(method, path, body=body, headers=headers or {})
            resp = conn.getresponse()
            data = resp.read()
            resp_headers = {k.lower(): v for k, v in resp.getheaders()}
            return resp.status, resp_headers, data
        finally:
            conn.close()

    def test_sync_async_routing_request_and_response(self) -> None:
        app = App(max_body_bytes=1024, request_timeout=1.0)

        def hello(req, res):
            res.set("X-App", "Sadeh").json({"message": "hello", "id": req.request_id})

        def user_detail(req, res):
            res.json(
                {
                    "id": req.params["id"],
                    "query": req.query,
                    "cookie": req.cookies.get("session"),
                    "custom": req.get("X-Custom"),
                    "ip": req.ip,
                }
            )

        async def create_item(req, res):
            await asyncio.sleep(0.01)
            res.status(201).json({"created": True, "data": req.body})

        def redirect_home(req, res):
            res.redirect("/", status=307)

        def empty_resp(req, res):
            res.empty()

        def double_send(req, res):
            res.send("first")
            caught = False
            try:
                res.send("second")
            except ResponseAlreadySentError:
                caught = True
            if not caught:
                raise AssertionError("expected ResponseAlreadySentError")

        def crlf_guard(req, res):
            try:
                res.set("X-Bad", "ok\r\nInjected: yes")
            except ValueError:
                return res.json({"blocked": True})
            res.json({"blocked": False})

        def crash(req, res):
            raise RuntimeError("secret-internal-detail")

        def silent(req, res):
            return None

        async def slow(req, res):
            await asyncio.sleep(2.0)
            res.send("too late")

        users = Router()
        users.get("/:id", user_detail)

        app.get("/hello", hello)
        app.use("/api/users", users)
        app.post("/items", create_item)
        app.get("/go", redirect_home)
        app.get("/no-content", empty_resp)
        app.get("/double-send", double_send)
        app.get("/crlf", crlf_guard)
        app.get("/crash", crash)
        app.get("/silent", silent)
        app.get("/slow", slow)

        server = self._start(app)

        # Sync JSON + custom header + x-request-id
        status, headers, raw = self._request(server.port, "GET", "/hello")
        self.assertEqual(status, 200)
        self.assertEqual(headers.get("x-app"), "Sadeh")
        self.assertTrue(headers.get("x-request-id"))
        payload = json.loads(raw)
        self.assertEqual(payload["message"], "hello")
        self.assertEqual(payload["id"], headers["x-request-id"])

        # HEAD fallback preserves content-length and omits body
        status, headers, raw = self._request(server.port, "HEAD", "/hello")
        self.assertEqual(status, 200)
        self.assertEqual(raw, b"")
        self.assertGreater(int(headers["content-length"]), 0)

        # 405 Method Not Allowed with Allow header
        status, headers, _ = self._request(server.port, "DELETE", "/hello")
        self.assertEqual(status, 405)
        self.assertEqual(headers.get("allow"), "GET, HEAD")

        # 404 Not Found
        status, _, _ = self._request(server.port, "GET", "/does-not-exist")
        self.assertEqual(status, 404)

        # Router mount, params, repeated query params, cookies, case-insensitive header
        status, _, raw = self._request(
            server.port,
            "GET",
            "/api/users/42?tag=a&tag=b&single=1",
            headers={"Cookie": "session=abc123", "X-Custom": "val"},
        )
        self.assertEqual(status, 200)
        data = json.loads(raw)
        self.assertEqual(data["id"], "42")
        self.assertEqual(data["query"], {"tag": ["a", "b"], "single": "1"})
        self.assertEqual(data["cookie"], "abc123")
        self.assertEqual(data["custom"], "val")

        # Async POST JSON body parsing + status chaining
        status, _, raw = self._request(
            server.port,
            "POST",
            "/items",
            body=json.dumps({"name": "book", "ok": True}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
        )
        self.assertEqual(status, 201)
        self.assertEqual(
            json.loads(raw),
            {"created": True, "data": {"name": "book", "ok": True}},
        )

        # 413 body limit enforcement
        status, _, _ = self._request(
            server.port,
            "POST",
            "/items",
            body=b"x" * 2048,
            headers={"Content-Type": "text/plain"},
        )
        self.assertEqual(status, 413)

        # Redirect & empty
        status, headers, _ = self._request(server.port, "GET", "/go")
        self.assertEqual(status, 307)
        self.assertEqual(headers.get("location"), "/")
        status, _, raw = self._request(server.port, "GET", "/no-content")
        self.assertEqual(status, 204)
        self.assertEqual(raw, b"")

        # Guards: double-send and CRLF header injection
        status, _, raw = self._request(server.port, "GET", "/double-send")
        self.assertEqual(status, 200)
        self.assertEqual(raw, b"first")
        status, _, raw = self._request(server.port, "GET", "/crlf")
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(raw), {"blocked": True})

        # Unhandled exception returns 500 without leaking internal error text
        status, _, raw = self._request(server.port, "GET", "/crash")
        self.assertEqual(status, 500)
        self.assertNotIn(b"secret-internal-detail", raw)

        # Silent handler returns 500 instead of hanging
        status, _, _ = self._request(server.port, "GET", "/silent")
        self.assertEqual(status, 500)

        # Request timeout returns 504
        status, _, _ = self._request(server.port, "GET", "/slow")
        self.assertEqual(status, 504)

    def test_routing_edge_cases_json_guards_and_keep_alive(self) -> None:
        app = App()

        def archive(req, res):
            res.json({"year": req.params.get("year")})

        def files(req, res):
            res.json({"filepath": req.params["filepath"]})

        def method_echo(req, res):
            res.json({"method": req.method})

        def invalid_json(req, res):
            try:
                _ = req.body
            except ValueError:
                return res.status(400).json({"invalid_json": True})
            res.json({"invalid_json": False})

        def nan_guard(req, res):
            try:
                res.json({"bad": float("nan")})
            except ValueError:
                return res.json({"blocked": True})
            res.json({"blocked": False})

        def circular_guard(req, res):
            obj = {}
            obj["self"] = obj
            try:
                res.json(obj)
            except ValueError:
                return res.json({"blocked": True})
            res.json({"blocked": False})

        def echo_raw(req, res):
            res.set("Content-Type", "application/octet-stream").send(req.raw_body)

        app.get("/archive/:year?", archive)
        app.get("/files/*filepath", files)
        app.put("/resource", method_echo)
        app.patch("/resource", method_echo)
        app.options("/resource", method_echo)
        app.all("/any", method_echo)
        app.post("/json-check", invalid_json)
        app.get("/nan", nan_guard)
        app.get("/circular", circular_guard)
        app.post("/raw", echo_raw)

        server = self._start(app)

        # Optional parameter absent and present
        _, _, raw = self._request(server.port, "GET", "/archive")
        self.assertEqual(json.loads(raw), {"year": None})
        _, _, raw = self._request(server.port, "GET", "/archive/2026")
        self.assertEqual(json.loads(raw), {"year": "2026"})

        # Named wildcard capture
        _, _, raw = self._request(server.port, "GET", "/files/a/b/logo.png")
        self.assertEqual(json.loads(raw), {"filepath": "a/b/logo.png"})

        # PUT, PATCH, OPTIONS, ALL
        for method in ("PUT", "PATCH", "OPTIONS"):
            status, _, raw = self._request(server.port, method, "/resource")
            self.assertEqual(status, 200)
            self.assertEqual(json.loads(raw), {"method": method})
        for method in ("GET", "POST", "DELETE"):
            status, _, raw = self._request(server.port, method, "/any")
            self.assertEqual(status, 200)
            self.assertEqual(json.loads(raw), {"method": method})

        # Invalid JSON body surfaces ValueError cleanly
        status, _, raw = self._request(
            server.port,
            "POST",
            "/json-check",
            body=b"{not-json",
            headers={"Content-Type": "application/json"},
        )
        self.assertEqual(status, 400)
        self.assertEqual(json.loads(raw), {"invalid_json": True})

        # Strict JSON guards: NaN and circular dict
        _, _, raw = self._request(server.port, "GET", "/nan")
        self.assertEqual(json.loads(raw), {"blocked": True})
        _, _, raw = self._request(server.port, "GET", "/circular")
        self.assertEqual(json.loads(raw), {"blocked": True})

        # Binary echo preserves raw bytes
        status, headers, raw = self._request(
            server.port,
            "POST",
            "/raw",
            body=b"\x00\x01\x02sadeh\xff",
            headers={"Content-Type": "application/octet-stream"},
        )
        self.assertEqual(status, 200)
        self.assertEqual(headers.get("content-type"), "application/octet-stream")
        self.assertEqual(raw, b"\x00\x01\x02sadeh\xff")

        # Keep-alive reuse over a single HTTP/1.1 connection
        conn = http.client.HTTPConnection("127.0.0.1", server.port, timeout=5)
        try:
            for year in ("2024", "2025", "2026"):
                conn.request("GET", f"/archive/{year}", headers={"Connection": "keep-alive"})
                resp = conn.getresponse()
                self.assertEqual(resp.status, 200)
                self.assertEqual(json.loads(resp.read()), {"year": year})
        finally:
            conn.close()


if __name__ == "__main__":
    unittest.main()
