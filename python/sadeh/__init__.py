"""Sadeh — Simple to Build. Powerful to Run."""

from typing import TYPE_CHECKING

from sadeh.app import App, ManagedServerHandle
from sadeh.auth import auth, oauth
from sadeh.errors import (
    InvalidRouteError,
    NativeExtensionNotBuiltError,
    ResponseAlreadySentError,
    SadehError,
)
from sadeh.jobs import task
from sadeh.rooms import Room, RoomSocket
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
from sadeh.validation import validate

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

__version__ = "0.2.0"

__all__ = [
    "App",
    "ManagedServerHandle",
    "Router",
    "Request",
    "Response",
    "UploadedFile",
    "WebSocket",
    "Room",
    "RoomSocket",
    "NextFunc",
    "RouteHandler",
    "MiddlewareHandler",
    "WebSocketHandler",
    "WebSocketAuthHandler",
    "ErrorHandler",
    "static",
    "upload",
    "validate",
    "auth",
    "oauth",
    "task",
    "SadehError",
    "InvalidRouteError",
    "NativeExtensionNotBuiltError",
    "ResponseAlreadySentError",
    "__version__",
]
