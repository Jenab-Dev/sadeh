"""Tests for Sadeh v0.2.0 simplified DX APIs:
- `app.room("/ws/:room")` event-based WebSocket rooms
- `validate({...})` shorthand middleware
- `auth` unified facade (`setup`, `hash`, `check`, `token`, `tokens`, `protect`, `ws_auth`)
- `oauth` universal OAuth 2.0 / OIDC helper with PKCE (S256) and CSRF state cookie
- `Response` sugar: `res.ok`, `res.created`, `res.html`, `res.error`
"""

from __future__ import annotations

import base64
import hashlib
import http.client
import json
import os
import socket
import struct
import unittest
import urllib.parse

from sadeh import App, Request, Response, RoomSocket, auth, oauth, validate


def _ws_open(host: str, port: int, path: str):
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
            break
        buf += chunk
    head, rest = buf.split(b"\r\n\r\n", 1)
    return sock, head.decode("latin-1").split("\r\n", 1)[0], rest


def _ws_send(sock: socket.socket, text: str) -> None:
    payload = text.encode("utf-8")
    mask = os.urandom(4)
    hdr = bytearray([0x81])
    if len(payload) < 126:
        hdr.append(0x80 | len(payload))
    else:
        hdr.append(0x80 | 126)
        hdr.extend(struct.pack("!H", len(payload)))
    hdr.extend(mask)
    hdr.extend(bytes(b ^ mask[i % 4] for i, b in enumerate(payload)))
    sock.sendall(hdr)


def _ws_recv(sock: socket.socket, buf: bytearray) -> str:
    while len(buf) < 2:
        buf.extend(sock.recv(4096))
    length = buf[1] & 0x7F
    idx = 2
    if length == 126:
        while len(buf) < 4:
            buf.extend(sock.recv(4096))
        length = struct.unpack("!H", buf[2:4])[0]
        idx = 4
    while len(buf) < idx + length:
        buf.extend(sock.recv(4096))
    data = bytes(buf[idx : idx + length])
    del buf[: idx + length]
    return data.decode("utf-8")


class SimpleDxTests(unittest.TestCase):
    def test_validate_auth_response_sugar_and_oauth(self) -> None:
        secret = "unit-test-super-secret-jwt-key-32b"
        auth.setup(secret=secret)

        app = App()

        def register(req: Request, res: Response):
            pw_hash = auth.hash(req.body["password"])
            self.assertTrue(auth.check(req.body["password"], pw_hash))
            tok = auth.token({"sub": req.body["email"], "role": req.body["role"]})
            res.created({"user": req.body, "token": tok})

        app.post(
            "/register",
            validate(
                {
                    "email": "email",
                    "password": "string|min:8",
                    "age": "int|min:18?",
                    "role": "oneof:user,admin|default:user",
                }
            ),
            register,
        )
        app.get("/me", auth.protect(), lambda req, res: res.ok(req.user))
        app.get("/admin", auth.protect(role="admin"), lambda req, res: res.ok({"admin": True}))
        app.get("/page", lambda req, res: res.html("<h1>Hi</h1>"))
        app.get("/err400", lambda req, res: res.error("Bad input"))
        app.get("/err404", lambda req, res: res.error(404, "Missing"))

        # Fake outbound HTTP client verifying PKCE code_verifier & GitHub private email fetch
        seen_calls: list[tuple[str, str]] = []

        def fake_http(method: str, url: str, headers: dict[str, str], body: bytes | None):
            seen_calls.append((method, url))
            if url.endswith("/.well-known/openid-configuration"):
                return 200, {
                    "authorization_endpoint": "https://oidc.example/auth",
                    "token_endpoint": "https://oidc.example/token",
                    "userinfo_endpoint": "https://oidc.example/userinfo",
                }
            if url == "https://github.com/login/oauth/access_token":
                form = urllib.parse.parse_qs((body or b"").decode("utf-8"))
                self.assertIn("code_verifier", form)
                self.assertEqual(form["code"], ["abc123"])
                return 200, {"access_token": "gh_tok_1"}
            if url == "https://api.github.com/user":
                return 200, {"id": 99, "login": "arshia", "email": None, "avatar_url": "https://img/a.png"}
            if url == "https://api.github.com/user/emails":
                return 200, [{"email": "arshia@example.com", "primary": True, "verified": True}]
            return 404, {"error": "unexpected url"}

        async def on_oauth_success(user: dict, req: Request, res: Response):
            res.ok({"provider": user["provider"], "id": user["id"], "email": user["email"], "name": user["name"]})

        oauth.github(
            app,
            client_id="cid",
            client_secret="csec",
            redirect_uri="http://127.0.0.1:3000/auth/github/callback",
            on_success=on_oauth_success,
            http_fn=fake_http,
        )
        oauth.openid(
            app,
            "custom_oidc",
            issuer="https://oidc.example",
            client_id="oid",
            client_secret="osec",
            redirect_uri="http://127.0.0.1:3000/auth/custom_oidc/callback",
            on_success=on_oauth_success,
            http_fn=fake_http,
        )

        # Simple event-based WebSocket room with pre-handshake auth
        chat = app.room("/ws/:room", auth=auth.ws_auth)
        chat.on("message", lambda ws: None)  # replaced below
        chat._handlers.clear()
        chat.on("join", lambda ws: ws.emit({"joined": ws.user["sub"]}))
        chat.on("message", lambda ws, msg: ws.emit({"from": ws.user["sub"], "msg": msg}))
        chat.on("typing", lambda ws, data: ws.emit(data, event="typing", exclude_self=True))

        handle = app.start(port=0, host="127.0.0.1")
        try:
            conn = http.client.HTTPConnection(handle.host, handle.port, timeout=5)

            # 1. Validation failure auto-returns 400 JSON without on_error handler
            conn.request(
                "POST",
                "/register",
                body=json.dumps({"email": "bad", "password": "123", "age": 12}),
                headers={"Content-Type": "application/json"},
            )
            r = conn.getresponse()
            body = json.loads(r.read())
            self.assertEqual(r.status, 400)
            self.assertIn("email", body["details"])
            self.assertIn("password", body["details"])
            self.assertIn("age", body["details"])

            # 2. Validation success strips unknown fields, sets default role, hashes & issues token
            conn.request(
                "POST",
                "/register",
                body=json.dumps({"email": "A@Example.COM", "password": "long-password", "isAdmin": True}),
                headers={"Content-Type": "application/json"},
            )
            r = conn.getresponse()
            reg = json.loads(r.read())
            self.assertEqual(r.status, 201)
            self.assertEqual(reg["user"]["email"], "a@example.com")
            self.assertEqual(reg["user"]["role"], "user")
            self.assertNotIn("isAdmin", reg["user"])
            user_token = reg["token"]

            # 3. auth.protect() + role checks
            conn.request("GET", "/me")
            r = conn.getresponse()
            r.read()
            self.assertEqual(r.status, 401)
            conn.request("GET", "/me", headers={"Authorization": f"Bearer {user_token}"})
            r = conn.getresponse()
            self.assertEqual(r.status, 200)
            self.assertEqual(json.loads(r.read())["sub"], "a@example.com")

            conn.request("GET", "/admin", headers={"Authorization": f"Bearer {user_token}"})
            r = conn.getresponse()
            r.read()
            self.assertEqual(r.status, 403)
            admin_token = auth.token({"sub": "boss", "role": "admin"})
            conn.request("GET", "/admin", headers={"Authorization": f"Bearer {admin_token}"})
            r = conn.getresponse()
            r.read()
            self.assertEqual(r.status, 200)

            # 4. Response sugar
            conn.request("GET", "/page")
            r = conn.getresponse()
            self.assertEqual(r.status, 200)
            self.assertIn("text/html", r.getheader("Content-Type", ""))
            self.assertEqual(r.read(), b"<h1>Hi</h1>")

            conn.request("GET", "/err400")
            r = conn.getresponse()
            self.assertEqual(r.status, 400)
            self.assertEqual(json.loads(r.read()), {"error": "Bad input"})

            conn.request("GET", "/err404")
            r = conn.getresponse()
            self.assertEqual(r.status, 404)
            self.assertEqual(json.loads(r.read()), {"error": "Missing"})

            # 5. OAuth start -> redirect with PKCE + CSRF state cookies
            conn.request("GET", "/auth/github")
            r = conn.getresponse()
            r.read()
            self.assertEqual(r.status, 302)
            loc = r.getheader("Location", "")
            self.assertIn("github.com/login/oauth/authorize", loc)
            self.assertIn("code_challenge_method=S256", loc)
            parsed_loc = urllib.parse.urlparse(loc)
            state = urllib.parse.parse_qs(parsed_loc.query)["state"][0]
            set_cookies = r.headers.get_all("Set-Cookie") or []
            cookie_header = "; ".join(c.split(";", 1)[0] for c in set_cookies)

            # Mismatched state rejected with 400
            conn.request(
                "GET",
                "/auth/github/callback?code=abc123&state=wrong",
                headers={"Cookie": cookie_header},
            )
            r = conn.getresponse()
            r.read()
            self.assertEqual(r.status, 400)

            # Valid state exchanges code + PKCE verifier + fetches private GitHub email
            conn.request(
                "GET",
                f"/auth/github/callback?code=abc123&state={state}",
                headers={"Cookie": cookie_header},
            )
            r = conn.getresponse()
            oauth_user = json.loads(r.read())
            self.assertEqual(r.status, 200)
            self.assertEqual(
                oauth_user,
                {"provider": "github", "id": "99", "email": "arshia@example.com", "name": "arshia"},
            )
            conn.close()

            # 6. Event-based app.room() with pre-handshake auth
            s_bad, st_bad, _ = _ws_open(handle.host, handle.port, "/ws/lobby")
            s_bad.close()
            self.assertTrue(st_bad.startswith("HTTP/1.1 401"), st_bad)

            s1, st1, rem1 = _ws_open(handle.host, handle.port, f"/ws/lobby?token={user_token}")
            s2, st2, rem2 = _ws_open(handle.host, handle.port, f"/ws/lobby?token={admin_token}")
            try:
                self.assertTrue(st1.startswith("HTTP/1.1 101"), st1)
                self.assertTrue(st2.startswith("HTTP/1.1 101"), st2)
                b1, b2 = bytearray(rem1), bytearray(rem2)
                # s1 received own join, then s2's join
                self.assertEqual(json.loads(_ws_recv(s1, b1)), {"joined": "a@example.com"})
                self.assertEqual(json.loads(_ws_recv(s1, b1)), {"joined": "boss"})
                self.assertEqual(json.loads(_ws_recv(s2, b2)), {"joined": "boss"})

                # Plain message broadcast
                _ws_send(s1, "hello room")
                self.assertEqual(json.loads(_ws_recv(s1, b1)), {"from": "a@example.com", "msg": "hello room"})
                self.assertEqual(json.loads(_ws_recv(s2, b2)), {"from": "a@example.com", "msg": "hello room"})

                # Custom event with exclude_self=True (only s2 receives)
                _ws_send(s1, json.dumps({"event": "typing", "data": {"who": "a"}}))
                self.assertEqual(json.loads(_ws_recv(s2, b2)), {"event": "typing", "data": {"who": "a"}})
            finally:
                s1.close()
                s2.close()
        finally:
            handle.shutdown()


if __name__ == "__main__":
    unittest.main()
