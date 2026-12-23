"""Express-style route collection, WebSockets, middleware scoping, and nested routers."""

from __future__ import annotations

import inspect
from dataclasses import dataclass, field
from typing import TYPE_CHECKING, Any, Awaitable, Callable

from sadeh.errors import InvalidRouteError
from sadeh.middleware import NativeMiddleware
from sadeh.uploads import UploadSpec

if TYPE_CHECKING:
    from sadeh._core import Request, Response, WebSocket
    from sadeh.rooms import Room

NextFunc = Callable[[], Awaitable[Any]]
RouteHandler = Callable[["Request", "Response"], Any]
MiddlewareHandler = Callable[["Request", "Response", NextFunc], Any]
WebSocketHandler = Callable[["WebSocket"], Awaitable[Any]]
WebSocketAuthHandler = Callable[["Request"], Any]
ErrorHandler = Callable[[BaseException, "Request", "Response"], Any]

Handler = RouteHandler | MiddlewareHandler | Callable[..., Any]
RouteItem = Handler | UploadSpec

_SUPPORTED_METHODS = frozenset(
    {"GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "HEAD", "ALL"}
)


@dataclass(frozen=True, slots=True)
class RouteRecord:
    """Immutable route registration entry flattened before the Rust server starts."""

    method: str
    path: str
    handlers: tuple[RouteItem, ...]
    meta: dict[str, Any] = field(default_factory=dict)


@dataclass(frozen=True, slots=True)
class WebSocketRecord:
    """Immutable WebSocket route entry with optional pre-handshake HTTP `401` auth callback."""

    path: str
    handler: Handler
    auth: Handler | None = None


@dataclass(frozen=True, slots=True)
class MiddlewareRecord:
    """Immutable middleware registration scoped to a normalized URL prefix."""

    prefix: str
    target: NativeMiddleware | Handler


def normalize_path(path: str) -> str:
    """Normalize a route or prefix path while rejecting invalid patterns early."""
    if not isinstance(path, str):
        raise InvalidRouteError(f"route path must be a str (got {type(path).__name__})")
    stripped = path.strip()
    if not stripped:
        raise InvalidRouteError("route path must not be empty")
    if not stripped.startswith("/"):
        raise InvalidRouteError(f"route path must start with '/': {path!r}")
    parts = [segment for segment in stripped.split("/") if segment]
    return "/" if not parts else "/" + "/".join(parts)


def join_paths(prefix: str, path: str) -> str:
    """Join a mount prefix and child route path cleanly."""
    norm_prefix = normalize_path(prefix)
    norm_path = normalize_path(path)
    if norm_prefix == "/":
        return norm_path
    if norm_path == "/":
        return norm_prefix
    return f"{norm_prefix}{norm_path}"


def validate_handlers(handlers: tuple[Any, ...]) -> tuple[RouteItem, ...]:
    if not handlers:
        raise InvalidRouteError("route requires at least one callable handler")
    upload_count = 0
    callable_count = 0
    for item in handlers:
        if isinstance(item, UploadSpec):
            upload_count += 1
            if upload_count > 1:
                raise InvalidRouteError("only one upload() middleware may be attached per route")
        elif callable(item):
            callable_count += 1
        else:
            raise InvalidRouteError(
                f"route handler must be callable or UploadSpec (got {type(item).__name__})"
            )
    if callable_count == 0:
        raise InvalidRouteError("route requires at least one callable handler after upload()")
    return handlers


def wrap_ws_auth(handler: Handler, auth: Handler | None) -> Handler:
    if auth is None:
        return handler
    if not callable(auth):
        raise TypeError(f"WebSocket auth callback must be callable (got {type(auth).__name__})")
    auth_is_async = inspect.iscoroutinefunction(auth)

    async def _authed_ws(ws):
        identity = await auth(ws) if auth_is_async else auth(ws)
        if not identity:
            await ws.close(1008, "Unauthorized")
            return
        ws.user = identity
        await handler(ws)

    return _authed_ws


class Router:
    """Express-style modular router supporting HTTP routes, WebSockets, and scoped middleware."""

    def __init__(self) -> None:
        self._routes: list[RouteRecord] = []
        self._ws_routes: list[WebSocketRecord] = []
        self._middlewares: list[MiddlewareRecord] = []

    def _add(
        self,
        method: str,
        path: str,
        handlers: tuple[RouteItem, ...],
        meta: dict[str, Any] | None = None,
    ) -> Router:
        upper = method.upper()
        if upper not in _SUPPORTED_METHODS:
            raise InvalidRouteError(f"unsupported HTTP method: {method!r}")
        self._routes.append(
            RouteRecord(
                method=upper,
                path=normalize_path(path),
                handlers=validate_handlers(handlers),
                meta={k: v for k, v in (meta or {}).items() if v is not None},
            )
        )
        return self

    def get(
        self,
        path: str,
        *handlers: RouteItem,
        summary: str | None = None,
        description: str | None = None,
        tags: list[str] | None = None,
        request_schema: Any = None,
        responses: dict[str, Any] | None = None,
    ) -> Router:
        meta = {
            "summary": summary,
            "description": description,
            "tags": tags,
            "request_schema": request_schema,
            "responses": responses,
        }
        return self._add("GET", path, handlers, meta)

    def post(
        self,
        path: str,
        *handlers: RouteItem,
        summary: str | None = None,
        description: str | None = None,
        tags: list[str] | None = None,
        request_schema: Any = None,
        responses: dict[str, Any] | None = None,
    ) -> Router:
        meta = {
            "summary": summary,
            "description": description,
            "tags": tags,
            "request_schema": request_schema,
            "responses": responses,
        }
        return self._add("POST", path, handlers, meta)

    def put(
        self,
        path: str,
        *handlers: RouteItem,
        summary: str | None = None,
        description: str | None = None,
        tags: list[str] | None = None,
        request_schema: Any = None,
        responses: dict[str, Any] | None = None,
    ) -> Router:
        meta = {
            "summary": summary,
            "description": description,
            "tags": tags,
            "request_schema": request_schema,
            "responses": responses,
        }
        return self._add("PUT", path, handlers, meta)

    def patch(
        self,
        path: str,
        *handlers: RouteItem,
        summary: str | None = None,
        description: str | None = None,
        tags: list[str] | None = None,
        request_schema: Any = None,
        responses: dict[str, Any] | None = None,
    ) -> Router:
        meta = {
            "summary": summary,
            "description": description,
            "tags": tags,
            "request_schema": request_schema,
            "responses": responses,
        }
        return self._add("PATCH", path, handlers, meta)

    def delete(
        self,
        path: str,
        *handlers: RouteItem,
        summary: str | None = None,
        description: str | None = None,
        tags: list[str] | None = None,
        responses: dict[str, Any] | None = None,
    ) -> Router:
        meta = {
            "summary": summary,
            "description": description,
            "tags": tags,
            "responses": responses,
        }
        return self._add("DELETE", path, handlers, meta)

    def options(self, path: str, *handlers: RouteItem) -> Router:
        return self._add("OPTIONS", path, handlers)

    def head(self, path: str, *handlers: RouteItem) -> Router:
        return self._add("HEAD", path, handlers)

    def all(self, path: str, *handlers: RouteItem) -> Router:
        return self._add("ALL", path, handlers)

    def websocket(
        self,
        path: str,
        handler: WebSocketHandler,
        *,
        auth: WebSocketAuthHandler | None = None,
    ) -> Router:
        """Register a WebSocket endpoint without decorators.

        If `auth` is provided, it runs **before** the HTTP `101 Switching Protocols`
        upgrade with `(req)` and returning falsy/`None` rejects the handshake with `401`.
        A truthy JSON-serializable return value is attached to `ws.user`.
        """
        if not callable(handler):
            raise InvalidRouteError(
                f"WebSocket handler must be callable (got {type(handler).__name__})"
            )
        if not inspect.iscoroutinefunction(handler):
            raise InvalidRouteError("WebSocket handler must be defined with 'async def'")
        if auth is not None and not callable(auth):
            raise TypeError(f"WebSocket auth callback must be callable (got {type(auth).__name__})")
        self._ws_routes.append(
            WebSocketRecord(path=normalize_path(path), handler=handler, auth=auth)
        )
        return self

    def room(
        self,
        path: str,
        *,
        auth: WebSocketAuthHandler | None = None,
        room_param: str = "room",
        default_room: str = "general",
    ) -> Room:
        """Register a simple event-based WebSocket room (`chat.on('message', fn)`)."""
        from sadeh.rooms import Room

        norm_path = normalize_path(path)
        rm = Room(norm_path, room_param=room_param, default_room=default_room, auth=auth)
        self._ws_routes.append(
            WebSocketRecord(path=norm_path, handler=rm._build_ws_handler(), auth=auth)
        )
        return rm

    def use(
        self,
        prefix_or_item: str | Router | NativeMiddleware | MiddlewareHandler | Handler,
        *items: Router | NativeMiddleware | MiddlewareHandler | Handler,
    ) -> Router:
        """Mount a nested `Router` or attach native/custom middleware."""
        if isinstance(prefix_or_item, str):
            prefix = normalize_path(prefix_or_item)
            if not items:
                raise TypeError("use(prefix, ...) requires at least one Router or middleware")
            targets = items
        else:
            prefix = "/"
            targets = (prefix_or_item, *items)

        for target in targets:
            if isinstance(target, Router):
                for mw in target._middlewares:
                    self._middlewares.append(
                        MiddlewareRecord(
                            prefix=join_paths(prefix, mw.prefix),
                            target=mw.target,
                        )
                    )
                for record in target._routes:
                    self._routes.append(
                        RouteRecord(
                            method=record.method,
                            path=join_paths(prefix, record.path),
                            handlers=record.handlers,
                            meta=record.meta,
                        )
                    )
                for ws_rec in target._ws_routes:
                    self._ws_routes.append(
                        WebSocketRecord(
                            path=join_paths(prefix, ws_rec.path),
                            handler=ws_rec.handler,
                            auth=ws_rec.auth,
                        )
                    )
            elif isinstance(target, NativeMiddleware) or callable(target):
                self._middlewares.append(MiddlewareRecord(prefix=prefix, target=target))
            else:
                raise TypeError(
                    "use() expects a Router, built-in middleware from sadeh.middleware, "
                    f"or a callable middleware function (got {type(target).__name__})"
                )
        return self

    @property
    def routes(self) -> tuple[RouteRecord, ...]:
        return tuple(self._routes)

    @property
    def websocket_routes(self) -> tuple[WebSocketRecord, ...]:
        return tuple(self._ws_routes)

    @property
    def middlewares(self) -> tuple[MiddlewareRecord, ...]:
        return tuple(self._middlewares)
