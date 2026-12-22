"""Sadeh — Simple to Build. Powerful to Run."""

from typing import TYPE_CHECKING

from sadeh.app import App, ManagedServerHandle
from sadeh.errors import (
    InvalidRouteError,
    NativeExtensionNotBuiltError,
    ResponseAlreadySentError,
    SadehError,
)
from sadeh.router import (
    ErrorHandler,
    MiddlewareHandler,
    NextFunc,
    RouteHandler,
    Router,
    WebSocketAuthHandler,
    WebSocketHandler,
)
from sadeh.static import static
from sadeh.uploads import upload

if TYPE_CHECKING:
    from sadeh._core import Request, Response, UploadedFile, WebSocket
else:
    try:
        from sadeh._core import Request, Response, UploadedFile, WebSocket
    except ImportError:
        Request = None  # type: ignore[assignment,misc]
        Response = None  # type: ignore[assignment,misc]
        UploadedFile = None  # type: ignore[assignment,misc]
        WebSocket = None  # type: ignore[assignment,misc]

__version__ = "0.1.3"

__all__ = [
    "App",
    "ManagedServerHandle",
    "Router",
    "Request",
    "Response",
    "UploadedFile",
    "WebSocket",
    "NextFunc",
    "RouteHandler",
    "MiddlewareHandler",
    "WebSocketHandler",
    "WebSocketAuthHandler",
    "ErrorHandler",
    "static",
    "upload",
    "SadehError",
    "InvalidRouteError",
    "NativeExtensionNotBuiltError",
    "ResponseAlreadySentError",
    "__version__",
]
