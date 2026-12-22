"""Phase 4 tests: security headers, rate limit, gzip, IP filter, cookies, CSRF, Argon2id, JWT, RBAC, sessions, validation, and cache."""

from __future__ import annotations

import base64
import gzip
import http.client
import json
import pathlib
import sys
import time
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2] / "python"))

try:
    from sadeh import _core as _HAS_CORE  # noqa: F401
except ImportError:
    _HAS_CORE = None

from sadeh import App
from sadeh.auth import (
    AuthError,
    JWTManager,
    hash_password,
    require_auth,
    require_role,
    session,
    verify_password,
)
from sadeh.cache import Cache
from sadeh.cookies import sign_cookie, unsign_cookie
from sadeh.middleware import (
    body_limit,
    compress,
    csrf,
    ip_filter,
    json_parser,
    parse_duration,
    rate_limit,
    security_headers,
)
from sadeh.validation import Schema, ValidationError, fields


class TestPhase4ValidationAndCache(unittest.TestCase):
    def test_parse_duration(self) -> None:
        self.assertEqual(parse_duration("500ms"), 0.5)
        self.assertEqual(parse_duration("30s"), 30.0)
        self.assertEqual(parse_duration("1m"), 60.0)
        self.assertEqual(parse_duration("2h"), 7200.0)
        self.assertEqual(parse_duration("1d"), 86400.0)
        with self.assertRaises(ValueError):
            parse_duration("0m")
        with self.assertRaises(ValueError):
            parse_duration("abc")

    def test_schema_validation_and_mass_assignment_protection(self) -> None:
        user_schema = Schema(
            {
                "name": fields.string(required=True, min_length=2, trim=True),
                "email": fields.email(required=True),
                "age": fields.integer(min=18, max=120),
                "score": fields.number(min=0.0, default=1.5),
                "active": fields.boolean(default=True),
                "tags": fields.array(fields.string(min_length=1), max_length=3),
                "profile": fields.object({"bio": fields.string(max_length=50)}),
                "role": fields.string(choices=["user", "admin"], default="user"),
            }
        )

        clean = user_schema.validate(
            {
                "name": "  Arshia  ",
                "email": "ARSHIA@EXAMPLE.COM",
                "age": 25,
                "tags": ["rust", "python"],
                "profile": {"bio": "hi", "extra_nested": "stripped"},
                "is_superuser": True,  # must be stripped by default
            }
        )
        self.assertEqual(clean["name"], "Arshia")
        self.assertEqual(clean["email"], "arshia@example.com")
        self.assertEqual(clean["score"], 1.5)
        self.assertEqual(clean["role"], "user")
        self.assertNotIn("is_superuser", clean)
        self.assertNotIn("extra_nested", clean["profile"])

        with self.assertRaises(ValidationError) as ctx:
            user_schema.validate(
                {
                    "name": "A",
                    "email": "not-an-email",
                    "age": True,  # bool must NOT pass as integer
                    "tags": ["ok", ""],
                }
            )
        errs = ctx.exception.errors
        self.assertIn("name", errs)
        self.assertIn("email", errs)
        self.assertIn("age", errs)
        self.assertIn("tags", errs)

    def test_in_memory_cache_ttl_eviction_and_prefix_invalidation(self) -> None:
        cache = Cache(ttl=0.08, max_size=2)
        cache.set("users:1", {"id": 1})
        cache.set("users:2", {"id": 2})
        self.assertEqual(cache.get("users:1"), {"id": 1})
        cache.set("posts:1", {"id": 99})
        # max_size=2 evicted oldest ("users:1")
        self.assertIsNone(cache.get("users:1"))
        self.assertEqual(cache.get("users:2"), {"id": 2})
        self.assertEqual(cache.invalidate_prefix("users:"), 1)
        self.assertIsNone(cache.get("users:2"))
        time.sleep(0.1)
        self.assertIsNone(cache.get("posts:1"))
        val = cache.get_or_set("k", lambda: "computed")
        self.assertEqual(val, "computed")
        self.assertEqual(cache.get_or_set("k", lambda: "other"), "computed")


@unittest.skipIf(_HAS_CORE is None, "sadeh._core not compiled yet")
class TestPhase4ProductionHttp(unittest.TestCase):
    SECRET = "phase4-test-secret-key-minimum-32bytes"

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
    ) -> tuple[int, list[tuple[str, str]], bytes]:
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
        try:
            conn.request(method, path, body=body, headers=headers or {})
            resp = conn.getresponse()
            data = resp.read()
            raw_headers = [(k.lower(), v) for k, v in resp.getheaders()]
            return resp.status, raw_headers, data
        finally:
            conn.close()

    def test_argon2id_jwt_cookies_and_signed_values(self) -> None:
        hashed = hash_password("SadehStrongPass!9")
        self.assertTrue(hashed.startswith("$argon2id$"))
        self.assertTrue(verify_password("SadehStrongPass!9", hashed))
        self.assertFalse(verify_password("wrong", hashed))

        mgr = JWTManager()
        with self.assertRaises(AuthError):
            mgr.create({"sub": 1})  # must refuse without secret
        mgr.configure(secret=self.SECRET)
        pair = mgr.create_pair({"user_id": 7, "role": "admin"}, issuer="sadeh", audience="web")
        access = mgr.verify(
            pair["access_token"],
            expected_type="access",
            issuer="sadeh",
            audience="web",
        )
        self.assertEqual(access["user_id"], 7)
        with self.assertRaises(AuthError):
            mgr.verify(pair["refresh_token"], expected_type="access")

        # Forged alg=none token rejected
        hdr = base64.urlsafe_b64encode(b'{"alg":"none","typ":"JWT"}').rstrip(b"=").decode()
        pl = base64.urlsafe_b64encode(b'{"user_id":1,"type":"access"}').rstrip(b"=").decode()
        with self.assertRaises(AuthError):
            mgr.verify(f"{hdr}.{pl}.")

        signed = sign_cookie("alice", self.SECRET)
        self.assertEqual(unsign_cookie(signed, self.SECRET), "alice")
        self.assertIsNone(unsign_cookie(signed, "other-secret"))

    def test_security_headers_gzip_rate_limit_body_limit_ip_filter_auth_rbac_csrf_sessions(self) -> None:
        mgr = JWTManager(secret=self.SECRET)
        sess_mw = session(secret=self.SECRET, secure=False)

        app = App()
        app.use(security_headers(hsts_max_age=31536000))
        app.use(compress(min_size="128B"))
        app.use("/limited", rate_limit(max_requests=2, window="1m"))
        app.use("/tiny", body_limit("32B"))
        app.use("/blocked", ip_filter(deny=["127.0.0.1/32"]))
        app.use(json_parser())

        def big_json(req, res):
            res.json({"items": ["sadeh-compression-payload"] * 40})

        def cookies_route(req, res):
            res.cookie("a", "1", secure=False).cookie(
                "b", "secret", secure=False, signed=True, secret=self.SECRET
            ).clear_cookie("old", secure=False).json({"ok": True})

        def ok_route(req, res):
            res.json({"ok": True})

        async def admin_only(req, res):
            res.json({"user": req.user})

        def login_session(req, res):
            sess_mw.create(res, {"uid": 99})
            res.json({"logged_in": True})

        def whoami_session(req, res):
            res.json({"user": req.user})

        def logout_session(req, res):
            sess_mw.destroy(req, res)
            res.json({"logged_out": True})

        def crlf_cookie_guard(req, res):
            try:
                res.cookie("ok", "bad;value\r\ninjected", secure=False)
            except ValueError:
                return res.json({"blocked": True})
            res.json({"blocked": False})

        app.get("/big", big_json)
        app.get("/cookies", cookies_route)
        app.get("/cookie-guard", crlf_cookie_guard)
        app.get("/limited/ping", ok_route)
        app.post("/tiny/echo", ok_route)
        app.get("/blocked/secret", ok_route)
        app.get(
            "/admin",
            require_auth(secret=self.SECRET),
            require_role("admin"),
            admin_only,
        )
        app.use("/csrf", csrf(secure=False))
        app.get("/csrf/form", ok_route)
        app.post("/csrf/submit", ok_route)
        app.use("/sess", sess_mw)
        app.post("/sess/login", login_session)
        app.get("/sess/me", whoami_session)
        app.post("/sess/logout", logout_session)

        server = self._start(app)

        # Security headers + gzip compression
        status, hdrs, raw = self._request(
            server.port, "GET", "/big", headers={"Accept-Encoding": "gzip"}
        )
        hdr_map = dict(hdrs)
        self.assertEqual(status, 200)
        self.assertEqual(hdr_map["x-content-type-options"], "nosniff")
        self.assertEqual(hdr_map["x-frame-options"], "DENY")
        self.assertIn("max-age=31536000", hdr_map["strict-transport-security"])
        self.assertEqual(hdr_map.get("content-encoding"), "gzip")
        decompressed = json.loads(gzip.decompress(raw))
        self.assertEqual(len(decompressed["items"]), 40)

        # Multiple Set-Cookie headers appended (not overwritten) + clear_cookie
        status, hdrs, _ = self._request(server.port, "GET", "/cookies")
        self.assertEqual(status, 200)
        set_cookies = [v for k, v in hdrs if k == "set-cookie"]
        self.assertEqual(len(set_cookies), 3)
        self.assertTrue(any(c.startswith("a=1;") and "HttpOnly" in c for c in set_cookies))
        self.assertTrue(any(c.startswith("b=s:secret.") for c in set_cookies))
        self.assertTrue(any(c.startswith("old=;") and "Max-Age=0" in c for c in set_cookies))

        # CRLF/semicolon cookie injection guard
        status, _, raw = self._request(server.port, "GET", "/cookie-guard")
        self.assertEqual(json.loads(raw), {"blocked": True})

        # Rate limiter allows 2, blocks 3rd with 429 + Retry-After
        self.assertEqual(self._request(server.port, "GET", "/limited/ping")[0], 200)
        self.assertEqual(self._request(server.port, "GET", "/limited/ping")[0], 200)
        status, hdrs, _ = self._request(server.port, "GET", "/limited/ping")
        self.assertEqual(status, 429)
        self.assertIn("retry-after", dict(hdrs))

        # Per-prefix body_limit returns 413
        status, _, _ = self._request(
            server.port,
            "POST",
            "/tiny/echo",
            body=b"x" * 64,
            headers={"Content-Type": "text/plain"},
        )
        self.assertEqual(status, 413)

        # IP filter blocks 127.0.0.1 with 403
        status, _, _ = self._request(server.port, "GET", "/blocked/secret")
        self.assertEqual(status, 403)

        # Auth + RBAC: missing -> 401, wrong role -> 403, admin -> 200
        self.assertEqual(self._request(server.port, "GET", "/admin")[0], 401)
        user_tok = mgr.create({"user_id": 2, "role": "user"})
        self.assertEqual(
            self._request(
                server.port,
                "GET",
                "/admin",
                headers={"Authorization": f"Bearer {user_tok}"},
            )[0],
            403,
        )
        admin_tok = mgr.create({"user_id": 1, "role": "admin"})
        status, _, raw = self._request(
            server.port,
            "GET",
            "/admin",
            headers={"Authorization": f"Bearer {admin_tok}"},
        )
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(raw)["user"]["user_id"], 1)

        # Double-submit CSRF
        status, hdrs, _ = self._request(server.port, "GET", "/csrf/form")
        self.assertEqual(status, 200)
        csrf_cookie = [v for k, v in hdrs if k == "set-cookie"][0].split(";", 1)[0]
        csrf_val = csrf_cookie.split("=", 1)[1]
        self.assertEqual(self._request(server.port, "POST", "/csrf/submit")[0], 403)
        self.assertEqual(
            self._request(
                server.port,
                "POST",
                "/csrf/submit",
                headers={"Cookie": csrf_cookie, "X-CSRF-Token": csrf_val},
            )[0],
            200,
        )

        # Signed server-side session lifecycle
        status, hdrs, _ = self._request(server.port, "POST", "/sess/login")
        self.assertEqual(status, 200)
        sid_cookie = [v for k, v in hdrs if k == "set-cookie"][0].split(";", 1)[0]
        status, _, raw = self._request(
            server.port, "GET", "/sess/me", headers={"Cookie": sid_cookie}
        )
        self.assertEqual(json.loads(raw)["user"]["session"], {"uid": 99})
        self._request(server.port, "POST", "/sess/logout", headers={"Cookie": sid_cookie})
        status, _, raw = self._request(
            server.port, "GET", "/sess/me", headers={"Cookie": sid_cookie}
        )
        self.assertIsNone(json.loads(raw)["user"])


if __name__ == "__main__":
    unittest.main()
