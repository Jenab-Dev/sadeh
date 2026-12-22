"""Phase 6 extras tests: Brotli, multi-range HTTP Range, EdDSA JWT, pre-handshake
WebSocket 401 auth, async-generator res.stream(), optional S3/Cloudinary/Redis adapters,
and durable SQLiteJobQueue restart survival.
"""

from __future__ import annotations

import asyncio
import base64
import gzip
import hashlib
import http.client
import json
import os
import shutil
import socket
import struct
import tempfile
import time
import unittest
from pathlib import Path
from types import SimpleNamespace

from sadeh import App, static
from sadeh.auth import AuthError, generate_ed25519_keypair, jwt
from sadeh.cache.redis import RedisCache, RedisJobQueue, RedisSessionStore
from sadeh.jobs.sqlite_queue import SQLiteJobQueue
from sadeh.middleware import compress
from sadeh.uploads.cloudinary import CloudinaryStorage
from sadeh.uploads.s3 import S3Storage


def _ws_handshake(host: str, port: int, path: str, headers: dict[str, str] | None = None):
    sock = socket.create_connection((host, port), timeout=5)
    key = base64.b64encode(os.urandom(16)).decode("ascii")
    req_lines = [
        f"GET {path} HTTP/1.1",
        f"Host: {host}:{port}",
        "Upgrade: websocket",
        "Connection: Upgrade",
        f"Sec-WebSocket-Key: {key}",
        "Sec-WebSocket-Version: 13",
    ]
    for k, v in (headers or {}).items():
        req_lines.append(f"{k}: {v}")
    raw = ("\r\n".join(req_lines) + "\r\n\r\n").encode("ascii")
    sock.sendall(raw)
    buf = b""
    while b"\r\n\r\n" not in buf:
        chunk = sock.recv(4096)
        if not chunk:
            break
        buf += chunk
    head, rest = buf.split(b"\r\n\r\n", 1)
    head_str = head.decode("latin-1")
    status_line = head_str.split("\r\n", 1)[0]
    expected_accept = base64.b64encode(
        hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode("ascii")).digest()
    ).decode("ascii")
    return sock, status_line, head_str, rest, expected_accept


def _ws_recv_text(sock: socket.socket, initial: bytes = b"") -> str:
    buf = bytearray(initial)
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
    return bytes(buf[idx : idx + length]).decode("utf-8")


def _ws_send_close(sock: socket.socket) -> None:
    mask = os.urandom(4)
    payload = struct.pack("!H", 1000)
    masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
    frame = bytes([0x88, 0x80 | len(payload)]) + mask + masked
    try:
        sock.sendall(frame)
    except OSError:
        pass
    sock.close()


class _FakeS3Client:
    def __init__(self) -> None:
        self.uploads: list[tuple] = []
        self.deleted: list[dict] = []

    def upload_file(self, src, bucket, key, ExtraArgs=None):
        self.uploads.append((src, bucket, key, ExtraArgs))

    def delete_object(self, **kwargs):
        self.deleted.append(kwargs)


class _FakeCloudinaryUploader:
    def __init__(self) -> None:
        self.calls: list[tuple] = []

    def upload(self, src, **kwargs):
        self.calls.append(("upload", src, kwargs))
        return {"secure_url": f"https://res.cloudinary.com/demo/{kwargs.get('public_id', 'x')}.png"}

    def destroy(self, identifier, **kwargs):
        self.calls.append(("destroy", identifier, kwargs))
        return {"result": "ok"}


class _FakeRedis:
    def __init__(self) -> None:
        self.kv: dict[str, str] = {}
        self.lists: dict[str, list[str]] = {}
        self.zsets: dict[str, dict[str, float]] = {}

    def get(self, key):
        return self.kv.get(key)

    def set(self, key, val):
        self.kv[key] = val

    def setex(self, key, _ttl, val):
        self.kv[key] = val

    def delete(self, *keys):
        removed = 0
        for k in keys:
            if k in self.kv:
                del self.kv[k]
                removed += 1
        return removed

    def scan(self, cursor=0, match="*", count=200):
        prefix = match.rstrip("*")
        keys = [k for k in self.kv if k.startswith(prefix)]
        return 0, keys

    def rpush(self, key, val):
        self.lists.setdefault(key, []).append(val)

    def lpop(self, key):
        items = self.lists.get(key, [])
        return items.pop(0) if items else None

    def zadd(self, key, mapping):
        self.zsets.setdefault(key, {}).update(mapping)

    def zrangebyscore(self, key, lo, hi, start=0, num=100):
        items = [m for m, score in self.zsets.get(key, {}).items() if lo <= score <= hi]
        return items[start : start + num]

    def zrem(self, key, member):
        zs = self.zsets.get(key, {})
        if member in zs:
            del zs[member]
            return 1
        return 0


class Phase6ExtrasTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp_dir = Path(tempfile.mkdtemp(prefix="sadeh_p6_"))

    def tearDown(self) -> None:
        shutil.rmtree(self.tmp_dir, ignore_errors=True)

    def test_brotli_gzip_multirange_async_stream_and_prehandshake_ws_auth(self) -> None:
        static_file = self.tmp_dir / "alphabet.txt"
        static_file.write_text("abcdefghijklmnopqrstuvwxyz", encoding="utf-8")
        big_payload = {"data": "sadeh-brotli-payload-" * 120}

        app = App()
        app.use(compress(min_size=256, gzip=True, brotli=True, brotli_quality=4))
        app.use("/static", static(str(self.tmp_dir), index=None))

        def big_json(req, res):
            res.json(big_payload)

        async def stream_async(req, res):
            async def _gen():
                for i in range(4):
                    yield f"chunk-{i}|"
                    await asyncio.sleep(0.01)

            res.stream(_gen(), content_type="text/plain; charset=utf-8")

        def sync_auth(req):
            if req.get("Authorization") == "Bearer sync-ok":
                return {"user": "alice", "mode": "sync"}
            return None

        async def async_auth(req):
            await asyncio.sleep(0.005)
            if req.query.get("token") == "async-ok":
                return {"user": "bob", "mode": "async"}
            return None

        async def ws_whoami(ws):
            await ws.send_json(ws.user)
            await ws.receive_text()

        app.get("/big", big_json)
        app.get("/stream-async", stream_async)
        app.websocket("/ws-sync", ws_whoami, auth=sync_auth)
        app.websocket("/ws-async", ws_whoami, auth=async_auth)

        handle = app.start(port=0, host="127.0.0.1")
        try:
            conn = http.client.HTTPConnection(handle.host, handle.port, timeout=5)

            # 1. Brotli preferred when client sends `gzip, br`
            conn.request("GET", "/big", headers={"Accept-Encoding": "gzip, br"})
            r_br = conn.getresponse()
            br_body = r_br.read()
            self.assertEqual(r_br.status, 200)
            self.assertEqual(r_br.getheader("Content-Encoding"), "br")
            self.assertIn("Accept-Encoding", r_br.getheader("Vary", ""))
            self.assertLess(len(br_body), len(json.dumps(big_payload)))

            # 2. Gzip selected when `br;q=0, gzip;q=1`
            conn.request("GET", "/big", headers={"Accept-Encoding": "br;q=0, gzip;q=1"})
            r_gz = conn.getresponse()
            gz_body = r_gz.read()
            self.assertEqual(r_gz.status, 200)
            self.assertEqual(r_gz.getheader("Content-Encoding"), "gzip")
            self.assertEqual(json.loads(gzip.decompress(gz_body)), big_payload)

            # 3. Multi-range HTTP Range -> 206 multipart/byteranges
            conn.request("GET", "/static/alphabet.txt", headers={"Range": "bytes=0-3, 22-25"})
            r_mr = conn.getresponse()
            mr_body = r_mr.read()
            self.assertEqual(r_mr.status, 206)
            ct = r_mr.getheader("Content-Type", "")
            self.assertTrue(ct.startswith("multipart/byteranges; boundary="), ct)
            self.assertEqual(int(r_mr.getheader("Content-Length", "0")), len(mr_body))
            self.assertIn(b"Content-Range: bytes 0-3/26\r\n\r\nabcd", mr_body)
            self.assertIn(b"Content-Range: bytes 22-25/26\r\n\r\nwxyz", mr_body)

            # 4. Async generator streaming
            conn.request("GET", "/stream-async")
            r_st = conn.getresponse()
            st_body = r_st.read().decode("utf-8")
            self.assertEqual(r_st.status, 200)
            self.assertEqual(st_body, "chunk-0|chunk-1|chunk-2|chunk-3|")
            conn.close()

            # 5. Pre-handshake WebSocket HTTP 401 rejection (sync auth)
            sock, status, _, _, _ = _ws_handshake(handle.host, handle.port, "/ws-sync")
            sock.close()
            self.assertTrue(status.startswith("HTTP/1.1 401"), f"expected 401, got {status}")

            # 6. Accepted sync auth populates ws.user before handler runs
            sock, status, head, rest, accept = _ws_handshake(
                handle.host, handle.port, "/ws-sync", {"Authorization": "Bearer sync-ok"}
            )
            try:
                self.assertTrue(status.startswith("HTTP/1.1 101"), status)
                self.assertIn(accept, head)
                self.assertEqual(json.loads(_ws_recv_text(sock, rest)), {"user": "alice", "mode": "sync"})
            finally:
                _ws_send_close(sock)

            # 7. Pre-handshake async auth rejection & acceptance
            sock, status, _, _, _ = _ws_handshake(handle.host, handle.port, "/ws-async?token=wrong")
            sock.close()
            self.assertTrue(status.startswith("HTTP/1.1 401"), status)

            sock, status, _, rest, _ = _ws_handshake(handle.host, handle.port, "/ws-async?token=async-ok")
            try:
                self.assertTrue(status.startswith("HTTP/1.1 101"), status)
                self.assertEqual(json.loads(_ws_recv_text(sock, rest)), {"user": "bob", "mode": "async"})
            finally:
                _ws_send_close(sock)
        finally:
            handle.shutdown()

    def test_eddsa_jwt_roundtrip_and_alg_confusion_blocked(self) -> None:
        priv_b64, pub_b64 = generate_ed25519_keypair()
        _, other_pub = generate_ed25519_keypair()

        token = jwt.create_eddsa(
            {"sub": "u-1", "role": "admin"},
            private_key=priv_b64,
            issuer="sadeh-test",
            audience="api",
            expires="5m",
        )
        claims = jwt.verify_eddsa(token, public_key=pub_b64, issuer="sadeh-test", audience="api")
        self.assertEqual(claims["sub"], "u-1")
        self.assertEqual(claims["role"], "admin")

        # Wrong public key rejected
        with self.assertRaises(AuthError):
            jwt.verify_eddsa(token, public_key=other_pub)

        # Cross-algorithm confusion rejected both ways
        hs_tok = jwt.create({"sub": "u-1"}, secret=pub_b64, algorithm="HS256")
        with self.assertRaises(AuthError):
            jwt.verify_eddsa(hs_tok, public_key=pub_b64)
        with self.assertRaises(AuthError):
            jwt.verify(token, secret=pub_b64, algorithm="HS256")

    def test_optional_adapters_with_fake_clients(self) -> None:
        async def _run():
            fake_file = SimpleNamespace(
                path=str(self.tmp_dir / "img.png"),
                filename="abc.png",
                content_type="image/png",
            )
            fake_s3 = _FakeS3Client()
            s3 = S3Storage(
                "my-bucket",
                prefix="uploads",
                endpoint_url="http://minio.local:9000",
                client=fake_s3,
            )
            url = await s3.save(fake_file)
            self.assertEqual(url, "http://minio.local:9000/my-bucket/uploads/abc.png")
            self.assertEqual(fake_s3.uploads[0][2], "uploads/abc.png")
            self.assertEqual(fake_s3.uploads[0][3], {"ContentType": "image/png"})
            await s3.delete(url)
            self.assertEqual(fake_s3.deleted[0], {"Bucket": "my-bucket", "Key": "uploads/abc.png"})
            with self.assertRaises(ValueError):
                await s3.save(fake_file, key="../escape.png")

            fake_cloud = _FakeCloudinaryUploader()
            cloud = CloudinaryStorage(folder="avatars", uploader=fake_cloud)
            c_url = await cloud.save(fake_file)
            self.assertTrue(c_url.startswith("https://res.cloudinary.com/"))
            self.assertTrue(await cloud.delete("avatars/abc"))

            fake_redis = _FakeRedis()
            cache = RedisCache(client=fake_redis, prefix="app:")
            cache.set("k1", {"v": 42}, ttl=60)
            self.assertEqual(cache.get("k1"), {"v": 42})
            fake_redis.set("other:k", "keep")
            cache.clear()
            self.assertIsNone(cache.get("k1"))
            self.assertEqual(fake_redis.get("other:k"), "keep")

            sess = RedisSessionStore(client=fake_redis)
            sess.set("sid1", {"user": "arshia"}, 300)
            self.assertEqual(sess.get("sid1"), {"user": "arshia"})
            sess.delete("sid1")
            self.assertIsNone(sess.get("sid1"))

            rqueue = RedisJobQueue(client=fake_redis)
            await rqueue.enqueue("send_mail", ("a@b.com",), {"urgent": True})
            claimed = await rqueue.claim()
            self.assertEqual(claimed["name"], "send_mail")
            self.assertEqual(claimed["args"], ["a@b.com"])
            await rqueue.enqueue("later", (), {}, delay=0.01)
            await asyncio.sleep(0.03)
            self.assertEqual(await rqueue.promote_delayed(), 1)
            self.assertEqual((await rqueue.claim())["name"], "later")

        asyncio.run(_run())

    def test_sqlite_job_queue_survives_restart_and_retries(self) -> None:
        db_file = self.tmp_dir / "jobs.db"
        q1 = SQLiteJobQueue(db_file)
        job_id = q1.enqueue_sync("email", ("user@example.com",), {"n": 1}, max_retries=1)
        q1.close()

        # Reopen a brand-new queue instance simulating process restart.
        q2 = SQLiteJobQueue(db_file)
        try:
            job = q2.claim_sync(lease_seconds=1.0)
            self.assertIsNotNone(job)
            self.assertEqual(job["id"], job_id)
            self.assertEqual(job["attempts"], 1)

            # Retry once -> back to queued
            self.assertEqual(q2.retry_sync(job_id, error="transient", backoff_seconds=0.0), "queued")
            job_retry = q2.claim_sync(lease_seconds=1.0)
            self.assertEqual(job_retry["attempts"], 2)

            # Exceed max_retries -> permanently failed
            self.assertEqual(q2.retry_sync(job_id, error="boom", backoff_seconds=0.0), "failed")
            self.assertEqual(q2.stats()["failed"], 1)

            # Ack path on another job + expired lease recovery
            j2 = q2.enqueue_sync("report", ())
            _ = q2.claim_sync(lease_seconds=1.0)
            # Force lease expiry directly in SQLite to simulate crashed worker
            q2._conn.execute("UPDATE sadeh_jobs SET lease_until = ? WHERE id = ?", (time.time() - 5, j2))
            recovered = q2.claim_sync(lease_seconds=5.0)
            self.assertEqual(recovered["id"], j2)
            self.assertEqual(recovered["attempts"], 2)
            self.assertTrue(q2.ack_sync(j2))
            self.assertEqual(q2.stats()["completed"], 1)
        finally:
            q2.close()


if __name__ == "__main__":
    unittest.main()
