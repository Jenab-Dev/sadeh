"""Phase 1 Python API tests (runnable with stdlib unittest, no compiled extension needed)."""

from __future__ import annotations

import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2] / "python"))

from sadeh import (
    App,
    InvalidRouteError,
    NativeExtensionNotBuiltError,
    Router,
)
from sadeh.router import join_paths, normalize_path


def _noop(req, res):
    res.send("ok")


class TestPhase1Api(unittest.TestCase):
    def test_express_style_registration_and_chaining(self) -> None:
        app = App()
        returned = (
            app.get("/", _noop)
            .post("/items", _noop)
            .put("/items/:id", _noop)
            .patch("/items/:id", _noop)
            .delete("/items/:id", _noop)
            .options("/items", _noop)
            .head("/items", _noop)
            .all("/catch/*", _noop)
        )
        self.assertIs(returned, app)
        methods = [r.method for r in app.routes]
        self.assertEqual(
            methods,
            ["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "HEAD", "ALL"],
        )

    def test_nested_router_flattening_and_path_normalization(self) -> None:
        self.assertEqual(normalize_path("/api//users/"), "/api/users")
        self.assertEqual(normalize_path("/"), "/")
        self.assertEqual(join_paths("/api/users/", "/:id/"), "/api/users/:id")
        self.assertEqual(join_paths("/api/users", "/"), "/api/users")
        self.assertEqual(join_paths("/", "/health"), "/health")

        posts = Router().get("/", _noop).get("/:post_id", _noop)
        users = Router().get("/", _noop).use("/:user_id/posts", posts)
        app = App().use("/api/v1/users/", users)

        self.assertEqual(
            [(r.method, r.path) for r in app.routes],
            [
                ("GET", "/api/v1/users"),
                ("GET", "/api/v1/users/:user_id/posts"),
                ("GET", "/api/v1/users/:user_id/posts/:post_id"),
            ],
        )

    def test_rejects_invalid_paths_and_non_callable_handlers(self) -> None:
        app = App()
        with self.assertRaises(InvalidRouteError):
            app.get("no-leading-slash", _noop)
        with self.assertRaises(InvalidRouteError):
            app.get("   ", _noop)
        with self.assertRaises(InvalidRouteError):
            app.get("/ok", "not-callable")  # type: ignore[arg-type]

    def test_use_accepts_middleware_and_rejects_invalid_targets(self) -> None:
        app = App()
        app.use(_noop)
        self.assertEqual(len(app.middlewares), 1)
        with self.assertRaises(TypeError):
            app.use(123)  # type: ignore[arg-type]
        with self.assertRaises(TypeError):
            app.use("/api")

    def test_validates_server_config_and_port(self) -> None:
        with self.assertRaises(ValueError):
            App(max_connections=0)
        with self.assertRaises(ValueError):
            App(max_body_bytes=-1)
        with self.assertRaises(ValueError):
            App(request_timeout=0)
        with self.assertRaises(ValueError):
            App(max_connections=True)  # type: ignore[arg-type]

        app = App()
        with self.assertRaises(ValueError):
            app.listen(port=70000)
        with self.assertRaises(ValueError):
            app.start(port=-1)

    def test_missing_native_extension_raises_actionable_error(self) -> None:
        try:
            from sadeh import _core  # noqa: F401
        except ImportError:
            app = App().get("/", _noop)
            with self.assertRaises(NativeExtensionNotBuiltError) as ctx:
                app.start(port=0)
            self.assertIn("maturin develop", str(ctx.exception))
        else:
            self.skipTest("sadeh._core is already compiled")


if __name__ == "__main__":
    unittest.main()
