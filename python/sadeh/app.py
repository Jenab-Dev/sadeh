"""Express-style `App` facade backed by Sadeh's Rust HTTP, routing, WS, and middleware core."""

from __future__ import annotations

import inspect
from typing import TYPE_CHECKING, Any, Callable

from sadeh._native import load_native
from sadeh.middleware import NativeMiddleware
from sadeh.openapi import generate_openapi
from sadeh.router import (
    ErrorHandler,
    Handler,
    MiddlewareHandler,
    MiddlewareRecord,
    RouteItem,
    RouteRecord,
    Router,
    WebSocketAuthHandler,
    WebSocketHandler,
    WebSocketRecord,
    normalize_path,
)
from sadeh.uploads import UploadSpec

if TYPE_CHECKING:
    from sadeh._core import ServerHandle
    from sadeh.rooms import Room


def _validate_positive_int(name: str, value: int) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value <= 0:
        raise ValueError(f"{name} must be a positive integer (got {value!r})")
    return value


def _validate_positive_seconds(name: str, value: float) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)) or value <= 0:
        raise ValueError(f"{name} must be a positive number of seconds (got {value!r})")
    return float(value)


def _validate_port(port: int) -> None:
    if isinstance(port, bool) or not isinstance(port, int) or not (0 <= port <= 65535):
        raise ValueError(f"port must be an integer between 0 and 65535 (got {port!r})")


class ManagedServerHandle:
    """Wraps native `ServerHandle` to run `on_shutdown` lifecycle hooks cleanly."""

    def __init__(self, native_handle: ServerHandle, shutdown_hooks: list[Callable[[], Any]]) -> None:
        self._native = native_handle
        self._shutdown_hooks = shutdown_hooks
        self._stopped = False

    @property
    def host(self) -> str:
        return self._native.host

    @property
    def port(self) -> int:
        return self._native.port

    @property
    def url(self) -> str:
        return self._native.url

    def shutdown(self) -> None:
        if self._stopped:
            return
        self._stopped = True
        try:
            self._native.shutdown()
        finally:
            for hook in self._shutdown_hooks:
                hook()

    def __repr__(self) -> str:
        return repr(self._native)


class App:
    """Sadeh application instance with an Express-style, decorator-free API."""

    def __init__(
        self,
        *,
        max_connections: int = 4096,
        max_body_bytes: int = 10 * 1024 * 1024,
        request_timeout: float = 30.0,
        header_read_timeout: float = 10.0,
        keep_alive: bool = True,
        shutdown_timeout: float = 10.0,
        enable_request_id: bool = True,
        trust_proxy: bool = False,
        ws_heartbeat_interval: float | None = 30.0,
    ) -> None:
        ws_hb = (
            _validate_positive_seconds("ws_heartbeat_interval", ws_heartbeat_interval)
            if ws_heartbeat_interval is not None
            else None
        )
        self._config: dict[str, Any] = {
            "max_connections": _validate_positive_int("max_connections", max_connections),
            "max_body_bytes": _validate_positive_int("max_body_bytes", max_body_bytes),
            "request_timeout": _validate_positive_seconds("request_timeout", request_timeout),
            "header_read_timeout": _validate_positive_seconds(
                "header_read_timeout", header_read_timeout
            ),
            "keep_alive": bool(keep_alive),
            "shutdown_timeout": _validate_positive_seconds("shutdown_timeout", shutdown_timeout),
            "enable_request_id": bool(enable_request_id),
            "trust_proxy": bool(trust_proxy),
            "metrics_path": None,
            "ws_heartbeat_interval": ws_hb,
        }
        self._router = Router()
        self._error_handler: Callable[[BaseException, Any, Any], Any] | None = None
        self._startup_hooks: list[Callable[[], Any]] = []
        self._shutdown_hooks: list[Callable[[], Any]] = []

    def get(self, path: str, *handlers: RouteItem, **meta: Any) -> App:
        self._router.get(path, *handlers, **meta)
        return self

    def post(self, path: str, *handlers: RouteItem, **meta: Any) -> App:
        self._router.post(path, *handlers, **meta)
        return self

    def put(self, path: str, *handlers: RouteItem, **meta: Any) -> App:
        self._router.put(path, *handlers, **meta)
        return self

    def patch(self, path: str, *handlers: RouteItem, **meta: Any) -> App:
        self._router.patch(path, *handlers, **meta)
        return self

    def delete(self, path: str, *handlers: RouteItem, **meta: Any) -> App:
        self._router.delete(path, *handlers, **meta)
        return self

    def options(self, path: str, *handlers: RouteItem) -> App:
        self._router.options(path, *handlers)
        return self

    def head(self, path: str, *handlers: RouteItem) -> App:
        self._router.head(path, *handlers)
        return self

    def all(self, path: str, *handlers: RouteItem) -> App:
        self._router.all(path, *handlers)
        return self

    def websocket(
        self,
        path: str,
        handler: WebSocketHandler,
        *,
        auth: WebSocketAuthHandler | None = None,
    ) -> App:
        """Register a WebSocket endpoint without decorators."""
        self._router.websocket(path, handler, auth=auth)
        return self

    def room(
        self,
        path: str,
        *,
        auth: WebSocketAuthHandler | None = None,
        room_param: str = "room",
        default_room: str = "general",
    ) -> Room:
        """Create a dead-simple WebSocket room (`chat = app.room('/ws/:room')`)."""
        return self._router.room(
            path,
            auth=auth,
            room_param=room_param,
            default_room=default_room,
        )

    def use(
        self,
        prefix_or_item: str | Router | NativeMiddleware | MiddlewareHandler | Handler,
        *items: Router | NativeMiddleware | MiddlewareHandler | Handler,
    ) -> App:
        """Register built-in Rust middleware, custom Python middleware, or a `Router`."""
        self._router.use(prefix_or_item, *items)
        return self

    def register(self, plugin: Callable[..., Any], **options: Any) -> App:
        """Register a plugin function `plugin(app, **options)` without decorators."""
        if not callable(plugin):
            raise TypeError(f"plugin must be callable (got {type(plugin).__name__})")
        plugin(self, **options)
        return self

    def on_error(self, handler: ErrorHandler) -> App:
        """Register a custom error handler `(err, req, res)` (sync or async)."""
        if not callable(handler):
            raise TypeError(f"error handler must be callable (got {type(handler).__name__})")
        self._error_handler = handler
        return self

    def on_startup(self, hook: Callable[[], Any]) -> App:
        if not callable(hook):
            raise TypeError("startup hook must be callable")
        self._startup_hooks.append(hook)
        return self

    def on_shutdown(self, hook: Callable[[], Any]) -> App:
        if not callable(hook):
            raise TypeError("shutdown hook must be callable")
        self._shutdown_hooks.append(hook)
        return self

    def enable_metrics(self, path: str = "/metrics") -> App:
        """Expose Prometheus metrics directly from Rust (zero Python crossing)."""
        self._config["metrics_path"] = normalize_path(path)
        return self

    def enable_openapi(
        self,
        json_path: str = "/openapi.json",
        *,
        title: str = "Sadeh API",
        version: str = "1.0.0",
        description: str | None = None,
    ) -> App:
        """Serve an OpenAPI 3.1 JSON specification generated from registered routes."""
        normalized = normalize_path(json_path)

        def _serve_spec(req, res):
            spec = generate_openapi(
                self, title=title, version=version, description=description
            )
            res.json(spec)

        self._router.get(normalized, _serve_spec, summary="OpenAPI 3.1 specification")
        return self

    @property
    def routes(self) -> tuple[RouteRecord, ...]:
        return self._router.routes

    @property
    def websocket_routes(self) -> tuple[WebSocketRecord, ...]:
        return self._router.websocket_routes

    @property
    def middlewares(self) -> tuple[MiddlewareRecord, ...]:
        return self._router.middlewares

    def _build_native_app(self) -> Any:
        core = load_native()
        native = core.NativeApp(**self._config)

        for mw in self._router.middlewares:
            if isinstance(mw.target, NativeMiddleware):
                native.add_native_middleware(mw.target.kind, mw.prefix, mw.target.options)
            else:
                native.add_py_middleware(
                    mw.prefix,
                    mw.target,
                    inspect.iscoroutinefunction(mw.target),
                )

        for record in self._router.routes:
            upload_spec: UploadSpec | None = None
            chain: list[tuple[Callable[..., Any], bool]] = []
            for item in record.handlers:
                if isinstance(item, UploadSpec):
                    upload_spec = item
                else:
                    chain.append((item, inspect.iscoroutinefunction(item)))

            if upload_spec is not None and upload_spec.filename_callback is not None:
                cb = upload_spec.filename_callback

                def _apply_custom_filename(req, res, next, _cb=cb):
                    for file_list in req.files.values():
                        for uploaded in file_list:
                            uploaded._set_filename(_cb(uploaded.original_filename))
                    return next()

                chain.insert(0, (_apply_custom_filename, False))

            upload_opts = upload_spec.options if upload_spec is not None else None
            native.add_route_chain(record.method, record.path, chain, upload_opts)

        for ws_rec in self._router.websocket_routes:
            native.add_websocket(
                ws_rec.path,
                ws_rec.handler,
                ws_rec.auth,
                inspect.iscoroutinefunction(ws_rec.auth) if ws_rec.auth is not None else False,
            )

        if self._error_handler is not None:
            native.set_error_handler(
                self._error_handler,
                inspect.iscoroutinefunction(self._error_handler),
            )
        return native

    def start(self, port: int = 3000, host: str = "127.0.0.1") -> ManagedServerHandle:
        """Run startup hooks, start the Rust server in background, return managed handle."""
        _validate_port(port)
        native = self._build_native_app()
        for hook in self._startup_hooks:
            hook()
        handle = native.start_background(host=host, port=port)
        return ManagedServerHandle(handle, list(self._shutdown_hooks))

    def listen(
        self,
        port: int = 3000,
        host: str = "127.0.0.1",
        callback: Callable[[], Any] | None = None,
        *,
        reload: bool = False,
    ) -> None:
        """Start the Rust HTTP/WebSocket server and block until graceful shutdown.

        Set `reload=True` during development to auto-restart whenever `.py` files change.
        """
        _validate_port(port)
        if reload:
            from sadeh.reloader import is_reload_child, run_with_reloader

            if not is_reload_child():
                run_with_reloader()
                return
        native = self._build_native_app()
        for hook in self._startup_hooks:
            hook()
        if callback is not None:
            if not callable(callback):
                raise TypeError("listen callback must be callable")
            callback()
        try:
            native.listen(host=host, port=port)
        finally:
            for hook in self._shutdown_hooks:
                hook()
