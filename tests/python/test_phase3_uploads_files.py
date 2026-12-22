"""Phase 3 tests: streaming multipart uploads, UploadedFile API, static files, send_file/download/stream."""

from __future__ import annotations

import hashlib
import http.client
import json
import pathlib
import shutil
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2] / "python"))

try:
    from sadeh import _core as _HAS_CORE  # noqa: F401
except ImportError:
    _HAS_CORE = None

from sadeh import App, static, upload
from sadeh.uploads import LocalStorage


def _build_multipart(
    boundary: str,
    parts: list[tuple[str, str | None, str | None, bytes]],
) -> tuple[bytes, str]:
    """Build RFC 7578 multipart/form-data payload.

    Each part is `(field_name, filename_or_none, content_type_or_none, content_bytes)`.
    """
    chunks: list[bytes] = []
    for name, filename, content_type, data in parts:
        chunks.append(f"--{boundary}\r\n".encode("ascii"))
        if filename is not None:
            chunks.append(
                f'Content-Disposition: form-data; name="{name}"; filename="{filename}"\r\n'.encode(
                    "utf-8"
                )
            )
            ct = content_type or "application/octet-stream"
            chunks.append(f"Content-Type: {ct}\r\n\r\n".encode("utf-8"))
        else:
            chunks.append(
                f'Content-Disposition: form-data; name="{name}"\r\n\r\n'.encode("utf-8")
            )
        chunks.append(data)
        chunks.append(b"\r\n")
    chunks.append(f"--{boundary}--\r\n".encode("ascii"))
    return b"".join(chunks), f"multipart/form-data; boundary={boundary}"


class TestPhase3UploadsApi(unittest.TestCase):
    def test_upload_and_static_validation(self) -> None:
        spec = upload("image", max_size="5MB", allowed_types=["image/png"])
        self.assertEqual(spec.options["max_file_size"], 5_000_000)
        self.assertEqual(spec.options["max_files"], 1)
        multi = upload.multiple("photos", max_files=4, max_size="2MiB")
        self.assertEqual(multi.options["max_files"], 4)
        self.assertEqual(multi.options["max_total_size"], 8 * 1024 * 1024)
        with self.assertRaises(ValueError):
            upload("")
        with self.assertRaises(ValueError):
            upload("f", max_size="0B")
        with self.assertRaises(ValueError):
            upload("f", filename="invalid")
        with self.assertRaises(ValueError):
            upload.fields([])
        with self.assertRaises(ValueError):
            static(".", dotfiles="invalid")


@unittest.skipIf(_HAS_CORE is None, "sadeh._core not compiled yet")
class TestPhase3UploadsAndFilesHttp(unittest.TestCase):
    def setUp(self) -> None:
        self.handles = []
        self.tmp_root = pathlib.Path(tempfile.mkdtemp(prefix="sadeh_p3_test_"))
        self.upload_dir = self.tmp_root / "uploads"
        self.temp_dir = self.tmp_root / "temp"
        self.public_dir = self.tmp_root / "public"
        self.upload_dir.mkdir()
        self.temp_dir.mkdir()
        self.public_dir.mkdir()
        (self.public_dir / "index.html").write_text("<h1>Sadeh</h1>", encoding="utf-8")
        (self.public_dir / "style.css").write_text("body { color: #111; }", encoding="utf-8")
        (self.public_dir / ".env").write_text("SECRET=nope", encoding="utf-8")
        (self.tmp_root / "secret.txt").write_text("outside-root", encoding="utf-8")

    def tearDown(self) -> None:
        for handle in reversed(self.handles):
            handle.shutdown()
        shutil.rmtree(self.tmp_root, ignore_errors=True)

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
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=15)
        try:
            conn.request(method, path, body=body, headers=headers or {})
            resp = conn.getresponse()
            data = resp.read()
            resp_headers = {k.lower(): v for k, v in resp.getheaders()}
            return resp.status, resp_headers, data
        finally:
            conn.close()

    def test_single_multiple_fields_validation_cleanup_and_large_stream(self) -> None:
        app = App()
        storage = LocalStorage(self.upload_dir)
        unsaved_paths: list[str] = []

        async def upload_single(req, res):
            image = req.file
            self.assertIsNotNone(image)
            saved_path = await image.save(str(self.upload_dir) + "/")
            res.json(
                {
                    "filename": image.filename,
                    "original_filename": image.original_filename,
                    "content_type": image.content_type,
                    "size": image.size,
                    "extension": image.extension,
                    "url": image.url,
                    "path": saved_path,
                    "body": req.body,
                }
            )

        async def upload_no_save(req, res):
            unsaved_paths.append(req.file.path)
            res.json({"temp_seen": pathlib.Path(req.file.path).exists()})

        async def upload_and_delete(req, res):
            f = req.file
            saved = await storage.save(f)
            existed = pathlib.Path(saved).exists()
            deleted = await f.delete()
            res.json({"existed": existed, "deleted": deleted, "still_exists": pathlib.Path(saved).exists()})

        async def upload_gallery(req, res):
            items = req.files.get("images", [])
            saved = []
            for item in items:
                await item.save(str(self.upload_dir))
                saved.append(item.filename)
            res.json({"count": len(saved), "names": saved})

        async def upload_mixed(req, res):
            avatar = req.files["avatar"][0]
            docs = req.files["docs"]
            await avatar.save(str(self.upload_dir))
            for d in docs:
                await d.save(str(self.upload_dir))
            res.json({"avatar": avatar.filename, "docs": [d.filename for d in docs]})

        app.post(
            "/upload",
            upload(
                "image",
                max_size="1KB",
                allowed_types=["image/png", "image/jpeg"],
                allowed_extensions=[".png", ".jpg"],
                temp_dir=self.temp_dir,
                url_prefix="/media",
                required=True,
            ),
            upload_single,
        )
        app.post(
            "/upload-temp",
            upload("file", max_size="1KB", temp_dir=self.temp_dir, required=True),
            upload_no_save,
        )
        app.post(
            "/upload-delete",
            upload("file", max_size="1KB", temp_dir=self.temp_dir, required=True),
            upload_and_delete,
        )
        app.post(
            "/gallery",
            upload.multiple("images", max_files=3, max_size="1KB", temp_dir=self.temp_dir),
            upload_gallery,
        )
        app.post(
            "/mixed",
            upload.fields(
                [{"name": "avatar", "max_count": 1}, {"name": "docs", "max_count": 2}],
                temp_dir=self.temp_dir,
                filename=lambda orig: f"custom_{orig}",
            ),
            upload_mixed,
        )
        app.post(
            "/large",
            upload("blob", max_size="10MB", temp_dir=self.temp_dir),
            upload_single,
        )

        server = self._start(app)

        # Single upload with traversal filename + accompanying text field
        payload, ct = _build_multipart(
            "b1",
            [
                ("title", None, None, b"My Photo"),
                ("image", "../../evil.PNG", "image/png", b"\x89PNGdata123"),
            ],
        )
        status, _, raw = self._request(
            server.port, "POST", "/upload", body=payload, headers={"Content-Type": ct}
        )
        self.assertEqual(status, 200, raw)
        info = json.loads(raw)
        self.assertEqual(info["original_filename"], "evil.PNG")
        self.assertEqual(info["extension"], ".png")
        self.assertNotIn("..", info["filename"])
        self.assertTrue(info["filename"].endswith(".png"))
        self.assertEqual(info["url"], f"/media/{info['filename']}")
        self.assertEqual(info["body"], {"title": "My Photo"})
        self.assertEqual(pathlib.Path(info["path"]).read_bytes(), b"\x89PNGdata123")

        # Unsaved temp file is automatically cleaned up after handler returns
        payload, ct = _build_multipart(
            "b2", [("file", "note.txt", "text/plain", b"hello temp")]
        )
        status, _, raw = self._request(
            server.port, "POST", "/upload-temp", body=payload, headers={"Content-Type": ct}
        )
        self.assertEqual(status, 200)
        self.assertTrue(json.loads(raw)["temp_seen"])
        # Give Python GC/Drop a brief moment (sync Drop runs on PyRequest release)
        self.assertFalse(pathlib.Path(unsaved_paths[0]).exists())

        # LocalStorage save + delete
        status, _, raw = self._request(
            server.port, "POST", "/upload-delete", body=payload, headers={"Content-Type": ct}
        )
        self.assertEqual(status, 200)
        self.assertEqual(
            json.loads(raw), {"existed": True, "deleted": True, "still_exists": False}
        )

        # Disallowed MIME -> 415
        bad_mime, ct = _build_multipart(
            "b3", [("image", "bad.png", "text/html", b"<script>")]
        )
        status, _, _ = self._request(
            server.port, "POST", "/upload", body=bad_mime, headers={"Content-Type": ct}
        )
        self.assertEqual(status, 415)

        # Disallowed extension -> 415
        bad_ext, ct = _build_multipart(
            "b4", [("image", "bad.exe", "image/png", b"MZ")]
        )
        status, _, _ = self._request(
            server.port, "POST", "/upload", body=bad_ext, headers={"Content-Type": ct}
        )
        self.assertEqual(status, 415)

        # Oversized file -> 413 and temp dir stays clean (no leaked partial temp files)
        big, ct = _build_multipart("b5", [("image", "big.png", "image/png", b"x" * 2048)])
        status, _, _ = self._request(
            server.port, "POST", "/upload", body=big, headers={"Content-Type": ct}
        )
        self.assertEqual(status, 413)
        self.assertEqual(list(self.temp_dir.iterdir()), [])

        # Malformed multipart -> 400
        status, _, _ = self._request(
            server.port,
            "POST",
            "/upload",
            body=b"--b6\r\nbroken",
            headers={"Content-Type": "multipart/form-data; boundary=b6"},
        )
        self.assertEqual(status, 400)

        # Multiple upload (2 ok, 4 rejected)
        two_files, ct = _build_multipart(
            "b7",
            [
                ("images", "a.png", "image/png", b"aaa"),
                ("images", "b.png", "image/png", b"bbb"),
            ],
        )
        status, _, raw = self._request(
            server.port, "POST", "/gallery", body=two_files, headers={"Content-Type": ct}
        )
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(raw)["count"], 2)

        four_files, ct = _build_multipart(
            "b8",
            [("images", f"{i}.png", "image/png", b"x") for i in range(4)],
        )
        status, _, _ = self._request(
            server.port, "POST", "/gallery", body=four_files, headers={"Content-Type": ct}
        )
        self.assertEqual(status, 400)

        # Named fields + custom filename callable (sanitized)
        mixed, ct = _build_multipart(
            "b9",
            [
                ("avatar", "me.png", "image/png", b"img"),
                ("docs", "../one.txt", "text/plain", b"doc1"),
                ("docs", "two.txt", "text/plain", b"doc2"),
            ],
        )
        status, _, raw = self._request(
            server.port, "POST", "/mixed", body=mixed, headers={"Content-Type": ct}
        )
        self.assertEqual(status, 200)
        mixed_data = json.loads(raw)
        self.assertEqual(mixed_data["avatar"], "custom_me.png")
        self.assertEqual(mixed_data["docs"], ["custom_one.txt", "custom_two.txt"])

        # Large 5 MiB streaming upload integrity check
        blob = (b"SadehStream01234" * 64) * 5120  # 5 MiB
        expected_sha = hashlib.sha256(blob).hexdigest()
        large_payload, ct = _build_multipart(
            "b_large", [("blob", "video.bin", "application/octet-stream", blob)]
        )
        status, _, raw = self._request(
            server.port, "POST", "/large", body=large_payload, headers={"Content-Type": ct}
        )
        self.assertEqual(status, 200)
        large_info = json.loads(raw)
        actual_sha = hashlib.sha256(pathlib.Path(large_info["path"]).read_bytes()).hexdigest()
        self.assertEqual(actual_sha, expected_sha)
        self.assertEqual(list(self.temp_dir.iterdir()), [])

    def test_static_files_ranges_etag_traversal_send_file_download_and_stream(self) -> None:
        app = App()
        app.use("/public", static(self.public_dir, cache_control="public, max-age=120"))

        css_path = str(self.public_dir / "style.css")

        def send_css(req, res):
            res.send_file(css_path)

        def download_css(req, res):
            res.download(css_path, filename='evil"\r\nreport.css')

        def missing_file(req, res):
            try:
                res.send_file(str(self.public_dir / "nope.txt"))
            except FileNotFoundError:
                return res.status(404).json({"missing": True})
            res.json({"missing": False})

        def stream_chunks(req, res):
            def gen():
                for i in range(4):
                    yield f"chunk-{i};".encode("utf-8")

            res.stream(gen(), content_type="text/plain; charset=utf-8")

        app.get("/file", send_css)
        app.get("/dl", download_css)
        app.get("/missing-file", missing_file)
        app.get("/stream", stream_chunks)

        server = self._start(app)

        # Directory index
        status, headers, raw = self._request(server.port, "GET", "/public/")
        self.assertEqual(status, 200)
        self.assertEqual(raw, b"<h1>Sadeh</h1>")
        self.assertIn("text/html", headers["content-type"])

        # Static CSS + headers
        status, headers, raw = self._request(server.port, "GET", "/public/style.css")
        self.assertEqual(status, 200)
        self.assertEqual(raw, b"body { color: #111; }")
        self.assertEqual(headers["cache-control"], "public, max-age=120")
        self.assertEqual(headers["accept-ranges"], "bytes")
        etag = headers["etag"]
        last_mod = headers["last-modified"]

        # Conditional 304 via If-None-Match and If-Modified-Since
        status, _, raw = self._request(
            server.port, "GET", "/public/style.css", headers={"If-None-Match": etag}
        )
        self.assertEqual(status, 304)
        self.assertEqual(raw, b"")

        status, _, raw = self._request(
            server.port,
            "GET",
            "/public/style.css",
            headers={"If-Modified-Since": last_mod},
        )
        self.assertEqual(status, 304)
        self.assertEqual(raw, b"")

        # HEAD preserves Content-Length and strips body
        status, headers, raw = self._request(server.port, "HEAD", "/public/style.css")
        self.assertEqual(status, 200)
        self.assertEqual(raw, b"")
        self.assertEqual(int(headers["content-length"]), len(b"body { color: #111; }"))

        # Range request (206) and out-of-range (416)
        status, headers, raw = self._request(
            server.port, "GET", "/public/style.css", headers={"Range": "bytes=0-3"}
        )
        self.assertEqual(status, 206)
        self.assertEqual(raw, b"body")
        self.assertEqual(headers["content-range"], f"bytes 0-3/{len(b'body { color: #111; }')}")

        status, _, _ = self._request(
            server.port, "GET", "/public/style.css", headers={"Range": "bytes=9999-"}
        )
        self.assertEqual(status, 416)

        # Traversal & dotfile blocked
        status, _, _ = self._request(server.port, "GET", "/public/%2e%2e/secret.txt")
        self.assertEqual(status, 403)
        status, _, _ = self._request(server.port, "GET", "/public/.env")
        self.assertEqual(status, 403)

        # res.send_file, res.download, missing file, res.stream
        status, headers, raw = self._request(server.port, "GET", "/file")
        self.assertEqual(status, 200)
        self.assertEqual(raw, b"body { color: #111; }")

        status, headers, raw = self._request(server.port, "GET", "/dl")
        self.assertEqual(status, 200)
        self.assertIn("attachment; filename=", headers["content-disposition"])
        self.assertNotIn("\r", headers["content-disposition"])
        self.assertNotIn("\n", headers["content-disposition"])

        status, _, raw = self._request(server.port, "GET", "/missing-file")
        self.assertEqual(status, 404)
        self.assertEqual(json.loads(raw), {"missing": True})

        status, headers, raw = self._request(server.port, "GET", "/stream")
        self.assertEqual(status, 200)
        self.assertEqual(raw, b"chunk-0;chunk-1;chunk-2;chunk-3;")


if __name__ == "__main__":
    unittest.main()
