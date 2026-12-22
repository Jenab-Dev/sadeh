"""Phase 2 tests: Rust-native middleware, custom Python onion chains, and error handling."""

from __future__ import annotations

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

from sadeh import App, Router
from sadeh.middleware import cors, json_parser, logger, parse_size, urlencoded


class TestPhase2MiddlewareApi(unittest.TestCase):
    def test_parse_size_and_middleware_validation(self) -> None:
        self.assertEqual(parse_size(512), 512)
        self.assertEqual(parse_size("10MB"), 10_000_000)
        self.assertEqual(parse_size("2MiB"), 2 * 1024 * 1024)
        self.assertEqual(parse_size("512B"), 512)
        with self.assertRaises(ValueError):
            parse_size("0MB")
        with self.assertRaises(ValueError):
            parse_size("abc")
        with self.assertRaises(ValueError):
            cors(allow_credentials=True, origins="*")
        with self.assertRaises(ValueError):
            logger(format="invalid")
        with self.assertRaises(ValueError):
            urlencoded(max_fields=0)

    def test_router_mount_propagates_scoped_middleware_prefix(self) -> None:
        def mw(req, res, next):
            next()

        def handler(req, res):
            res.send("ok")

        sub = Router().use(mw).use(cors()).get("/items", mw, handler)
        app = App().use("/api/v1", sub)
        self.assertEqual([m.prefix for m in app.middlewares], ["/api/v1", "/api/v1"])
        self.assertEqual(app.routes[0].path, "/api/v1/items")
        self.assertEqual(len(app.routes[0].handlers), 2)


@unittest.skipIf(_HAS_CORE is None, "sadeh._core not compiled yet")
class TestPhase2MiddlewareHttp(unittest.TestCase):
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

    def test_rust_cors_json_and_urlencoded(self) -> None:
        app = App()
        app.use(
            cors(
                origins=["https://frontend.example"],
                allow_credentials=True,
                expose_headers=["X-Request-Id"],
            )
        )
        app.use(json_parser(limit="64B", strict=True))
        app.use(urlencoded(limit="1KB"))
        app.use(logger(format="json", skip_paths=["/submit"]))

        def submit(req, res):
            res.json({"body": req.body})

        app.post("/submit", submit)
        server = self._start(app)

        # Preflight OPTIONS succeeds without hitting route
        status, headers, _ = self._request(
            server.port,
            "OPTIONS",
            "/submit",
            headers={
                "Origin": "https://frontend.example",
                "Access-Control-Request-Method": "POST",
                "Access-Control-Request-Headers": "Content-Type, Authorization",
            },
        )
        self.assertEqual(status, 204)
        self.assertEqual(headers.get("access-control-allow-origin"), "https://frontend.example")
        self.assertEqual(headers.get("access-control-allow-credentials"), "true")
        self.assertIn("Origin", headers.get("vary", ""))

        # Disallowed origin gets no ACAO header
        status, headers, _ = self._request(
            server.port,
            "OPTIONS",
            "/submit",
            headers={
                "Origin": "https://evil.example",
                "Access-Control-Request-Method": "POST",
            },
        )
        self.assertEqual(status, 204)
        self.assertIsNone(headers.get("access-control-allow-origin"))

        # Malformed JSON rejected in Rust with 400 + CORS headers preserved
        status, headers, _ = self._request(
            server.port,
            "POST",
            "/submit",
            body=b"{oops",
            headers={
                "Content-Type": "application/json",
                "Origin": "https://frontend.example",
            },
        )
        self.assertEqual(status, 400)
        self.assertEqual(headers.get("access-control-allow-origin"), "https://frontend.example")

        # Strict mode rejects top-level primitive
        status, _, _ = self._request(
            server.port,
            "POST",
            "/submit",
            body=b'"hello"',
            headers={"Content-Type": "application/json"},
        )
        self.assertEqual(status, 400)

        # Valid JSON parsed in Rust
        status, headers, raw = self._request(
            server.port,
            "POST",
            "/submit",
            body=json.dumps({"name": "Arshia"}).encode("utf-8"),
            headers={
                "Content-Type": "application/json",
                "Origin": "https://frontend.example",
            },
        )
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(raw), {"body": {"name": "Arshia"}})
        self.assertEqual(headers.get("access-control-allow-origin"), "https://frontend.example")

        # Parser limit enforces 413
        status, _, _ = self._request(
            server.port,
            "POST",
            "/submit",
            body=json.dumps({"pad": "x" * 100}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
        )
        self.assertEqual(status, 413)

        # URL-encoded body parsed in Rust with repeated keys & plus/percent decoding
        status, _, raw = self._request(
            server.port,
            "POST",
            "/submit",
            body=b"name=Arshia+S&tag=a&tag=b%20c",
            headers={"Content-Type": "application/x-www-form-urlencoded"},
        )
        self.assertEqual(status, 200)
        self.assertEqual(
            json.loads(raw),
            {"body": {"name": "Arshia S", "tag": ["a", "b c"]}},
        )

    def test_async_onion_order_prefix_scope_fallback_and_error_handler(self) -> None:
        app = App()
        order: list[str] = []

        async def mw_global(req, res, next):
            order.append(f"global_before:{req.path}")
            req.user = {"role": "guest"}
            try:
                await next()
            except KeyError as exc:
                res.status(400).json({"caught": str(exc)})
            order.append(f"global_after:{req.path}")

        async def mw_admin(req, res, next):
            if req.get("Authorization") != "Bearer secret":
                return res.status(401).json({"error": "Unauthorized"})
            req.user = {"role": "admin"}
            await next()

        async def route_guard(req, res, next):
            order.append("route_guard")
            await next()

        async def admin_dash(req, res):
            order.append("admin_dash")
            res.json({"user": req.user})

        def public_ok(req, res):
            order.append("public_ok")
            res.json({"role": req.user["role"]})

        def boom_caught(req, res):
            raise KeyError("missing-field")

        def boom_uncaught(req, res):
            raise RuntimeError("kaboom")

        async def custom_error(err, req, res):
            res.status(502).json({"custom_error": type(err).__name__, "path": req.path})

        admin = Router()
        admin.use(mw_admin)
        admin.get("/dashboard", route_guard, admin_dash)

        app.use(mw_global)
        app.use("/admin", admin)
        app.get("/adminv2", public_ok)
        app.get("/caught", boom_caught)
        app.get("/uncaught", boom_uncaught)
        app.on_error(custom_error)

        server = self._start(app)

        # Segment boundary: /adminv2 must NOT trigger /admin middleware
        status, _, raw = self._request(server.port, "GET", "/adminv2")
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(raw), {"role": "guest"})

        # Auth short-circuits /admin/missing before 404 leaks route existence
        status, _, _ = self._request(server.port, "GET", "/admin/missing")
        self.assertEqual(status, 401)

        # Authorized /admin/dashboard runs global -> admin -> route_guard -> handler -> global_after
        order.clear()
        status, _, raw = self._request(
            server.port,
            "GET",
            "/admin/dashboard",
            headers={"Authorization": "Bearer secret"},
        )
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(raw), {"user": {"role": "admin"}})
        self.assertEqual(
            order,
            [
                "global_before:/admin/dashboard",
                "route_guard",
                "admin_dash",
                "global_after:/admin/dashboard",
            ],
        )

        # Authorized nonexistent path falls through to terminal 404
        status, _, _ = self._request(
            server.port,
            "GET",
            "/admin/nonexistent",
            headers={"Authorization": "Bearer secret"},
        )
        self.assertEqual(status, 404)

        # Upstream try/except catches downstream exception
        status, _, raw = self._request(server.port, "GET", "/caught")
        self.assertEqual(status, 400)
        self.assertIn("missing-field", json.loads(raw)["caught"])

        # Uncaught exception routes to async app.on_error handler
        status, _, raw = self._request(server.port, "GET", "/uncaught")
        self.assertEqual(status, 502)
        self.assertEqual(
            json.loads(raw),
            {"custom_error": "RuntimeError", "path": "/uncaught"},
        )

    def test_sync_onion_chain_double_next_and_sync_error_handler(self) -> None:
        app = App()
        trace: list[str] = []

        def mw1(req, res, next):
            trace.append("mw1_in")
            next()
            trace.append("mw1_out")

        def mw2(req, res, next):
            trace.append("mw2_in")
            next()
            trace.append("mw2_out")

        def handler(req, res):
            trace.append("handler")
            res.json({"trace": list(trace)})

        def double_next(req, res, next):
            next()
            try:
                next()
            except RuntimeError as exc:
                self.double_next_error = str(exc)
                raise

        def sync_boom(req, res):
            raise ValueError("sync-fail")

        def on_err(err, req, res):
            res.status(500).json({"err_type": type(err).__name__, "msg": str(err)})

        self.double_next_error = ""
        app.use("/sync", mw1, mw2)
        app.get("/sync/ok", handler)
        app.get("/double", double_next, handler)
        app.get("/sync-boom", sync_boom)
        app.on_error(on_err)

        server = self._start(app)

        status, _, raw = self._request(server.port, "GET", "/sync/ok")
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(raw), {"trace": ["mw1_in", "mw2_in", "handler"]})
        self.assertEqual(trace, ["mw1_in", "mw2_in", "handler", "mw2_out", "mw1_out"])

        # Double next() raises RuntimeError and returns 500 safely without double-sending
        status, _, _ = self._request(server.port, "GET", "/double")
        self.assertEqual(status, 500)
        self.assertIn("next()", self.double_next_error)

        # Uncaught sync exception before sending routes to sync app.on_error handler
        status, _, raw = self._request(server.port, "GET", "/sync-boom")
        self.assertEqual(status, 500)
        self.assertEqual(
            json.loads(raw),
            {"err_type": "ValueError", "msg": "sync-fail"},
        )


if __name__ == "__main__":
    unittest.main()
