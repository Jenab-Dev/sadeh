"""Type stubs for Sadeh's Rust-native extension module (`sadeh._core`)."""

from __future__ import annotations

from typing import Any, AsyncIterable, Callable, Iterable

class ResponseAlreadySentError(RuntimeError):
    """Raised when attempting to modify a response after it has been sent."""

class UploadedFile:
    """Handle for a streamed multipart file upload backed by a temp file on disk."""

    @property
    def field_name(self) -> str: ...
    @property
    def filename(self) -> str: ...
    @property
    def original_filename(self) -> str: ...
    @property
    def content_type(self) -> str: ...
    @property
    def size(self) -> int: ...
    @property
    def extension(self) -> str: ...
    @property
    def path(self) -> str: ...
    @property
    def url(self) -> str | None: ...
    @property
    def saved(self) -> bool: ...
    async def save(
        self,
        destination: str | None = None,
        filename: str | None = None,
    ) -> str: ...
    async def delete(self) -> bool: ...

class Request:
    """Incoming HTTP request keeping native Rust structures until accessed."""

    @property
    def method(self) -> str: ...
    @property
    def path(self) -> str: ...
    @property
    def url(self) -> str: ...
    @property
    def ip(self) -> str: ...
    @property
    def request_id(self) -> str: ...
    @property
    def params(self) -> dict[str, str]: ...
    @property
    def query(self) -> dict[str, str | list[str]]: ...
    @property
    def headers(self) -> dict[str, str]: ...
    @property
    def cookies(self) -> dict[str, str]: ...
    @property
    def raw_body(self) -> bytes: ...
    body: Any
    @property
    def file(self) -> UploadedFile | None: ...
    @property
    def files(self) -> dict[str, list[UploadedFile]]: ...
    user: Any

    def get(self, name: str) -> str | None:
        """Case-insensitive lookup for a single request header."""
        ...

class Response:
    """Outgoing HTTP response supporting fluent method chaining."""

    @property
    def status_code(self) -> int: ...
    @property
    def sent(self) -> bool: ...

    def status(self, code: int) -> Response:
        """Set the HTTP status code and return `self` for chaining."""
        ...

    def set(self, name: str, value: str) -> Response:
        """Set a response header and return `self` for chaining."""
        ...

    def header(self, name: str, value: str) -> Response:
        """Alias for `set(name, value)`."""
        ...

    def get(self, name: str) -> str | None:
        """Get a previously set response header."""
        ...

    def json(self, data: Any) -> Response:
        """Serialize `data` as JSON using Rust `serde_json` and send the response."""
        ...

    def ok(self, data: Any) -> Response:
        """Send a `200 OK` JSON response."""
        ...

    def created(self, data: Any) -> Response:
        """Send a `201 Created` JSON response."""
        ...

    def html(self, markup: str) -> Response:
        """Send an HTML response (`text/html; charset=utf-8`)."""
        ...

    def error(self, status_or_message: int | str, message: str | None = None) -> Response:
        """Send a JSON error response: `res.error(404, 'Not found')` or `res.error('Bad input')`."""
        ...

    def send(self, data: str | bytes | bytearray | dict[str, Any] | list[Any]) -> Response:
        """Send text, raw bytes, or JSON (`dict`/`list`)."""
        ...

    def empty(self, status: int | None = None) -> Response:
        """Send an empty response body (defaults to `204 No Content`)."""
        ...

    def redirect(self, url: str, status: int | None = None) -> Response:
        """Send a 3xx redirect response (defaults to `302`)."""
        ...

    def send_file(
        self,
        path: str,
        *,
        cache_control: str | None = None,
        etag: bool = True,
        last_modified: bool = True,
    ) -> Response:
        """Stream a local file from disk with MIME detection, `ETag`, and `Last-Modified`."""
        ...

    def download(
        self,
        path: str,
        filename: str | None = None,
        *,
        cache_control: str | None = None,
    ) -> Response:
        """Stream a local file as an attachment download."""
        ...

    def stream(
        self,
        source: Iterable[str | bytes | bytearray] | AsyncIterable[str | bytes | bytearray],
        *,
        content_type: str = "application/octet-stream",
    ) -> Response:
        """Stream chunks from a sync or async iterable/generator with backpressure."""
        ...

    def cookie(
        self,
        name: str,
        value: str,
        *,
        max_age: int | None = None,
        expires: str | None = None,
        path: str = "/",
        domain: str | None = None,
        secure: bool = True,
        http_only: bool = True,
        same_site: str = "Lax",
        signed: bool = False,
        secret: str | None = None,
    ) -> Response:
        """Set an HTTP cookie with secure defaults (`HttpOnly`, `Secure`, `SameSite=Lax`)."""
        ...

    def clear_cookie(
        self,
        name: str,
        *,
        path: str = "/",
        domain: str | None = None,
        secure: bool = True,
        http_only: bool = True,
        same_site: str = "Lax",
    ) -> Response:
        """Expire and clear a cookie by name."""
        ...

class WebSocket:
    """Active RFC 6455 WebSocket connection backed by Rust `WsHub`."""

    @property
    def id(self) -> int: ...
    @property
    def path(self) -> str: ...
    @property
    def url(self) -> str: ...
    @property
    def ip(self) -> str: ...
    @property
    def params(self) -> dict[str, str]: ...
    @property
    def query(self) -> dict[str, str | list[str]]: ...
    @property
    def headers(self) -> dict[str, str]: ...
    @property
    def cookies(self) -> dict[str, str]: ...
    @property
    def closed(self) -> bool: ...
    user: Any

    def get(self, name: str) -> str | None: ...
    def join(self, room: str) -> None: ...
    def leave(self, room: str) -> None: ...
    def broadcast(
        self,
        data: str | bytes | bytearray,
        *,
        room: str | None = None,
        exclude_self: bool = False,
    ) -> int: ...
    def broadcast_json(
        self,
        data: Any,
        *,
        room: str | None = None,
        exclude_self: bool = False,
    ) -> int: ...
    async def send_text(self, text: str) -> None: ...
    async def send_bytes(self, data: bytes) -> None: ...
    async def send_json(self, data: Any) -> None: ...
    async def receive(self) -> dict[str, Any]: ...
    async def receive_text(self) -> str | None: ...
    async def receive_bytes(self) -> bytes | None: ...
    async def receive_json(self) -> Any: ...
    async def close(self, code: int = 1000, reason: str | None = None) -> None: ...

class ServerHandle:
    """Handle returned by `App.start()` for controlling a background server."""

    @property
    def host(self) -> str: ...
    @property
    def port(self) -> int: ...
    @property
    def url(self) -> str: ...
    def shutdown(self) -> None: ...

class NativeApp:
    def __init__(
        self,
        max_connections: int = 4096,
        max_body_bytes: int = 10485760,
        request_timeout: float = 30.0,
        header_read_timeout: float = 10.0,
        keep_alive: bool = True,
        shutdown_timeout: float = 10.0,
        enable_request_id: bool = True,
        trust_proxy: bool = False,
        metrics_path: str | None = None,
        ws_heartbeat_interval: float | None = 30.0,
    ) -> None: ...
    def add_websocket(
        self,
        path: str,
        handler: Callable[..., Any],
        auth: Callable[..., Any] | None = None,
        auth_is_async: bool = False,
    ) -> None: ...
    def add_route(
        self,
        method: str,
        path: str,
        handler: Callable[..., Any],
        is_async: bool,
    ) -> None: ...
    def add_route_chain(
        self,
        method: str,
        path: str,
        handlers: list[tuple[Callable[..., Any], bool]],
        upload_options: dict[str, Any] | None = None,
    ) -> None: ...
    def add_py_middleware(
        self,
        prefix: str,
        handler: Callable[..., Any],
        is_async: bool,
    ) -> None: ...
    def add_native_middleware(
        self,
        kind: str,
        prefix: str,
        options: dict[str, Any],
    ) -> None: ...
    def set_error_handler(self, handler: Callable[..., Any], is_async: bool) -> None: ...
    def listen(self, host: str = "127.0.0.1", port: int = 3000) -> None: ...
    def start_background(self, host: str = "127.0.0.1", port: int = 3000) -> ServerHandle: ...

def hash_password(password: str) -> str: ...
def verify_password(password: str, hashed: str) -> bool: ...
def jwt_create(payload: dict[str, Any], secret: str) -> str: ...
def jwt_verify(
    token: str,
    secret: str,
    *,
    issuer: str | None = None,
    audience: str | None = None,
    leeway: int = 0,
) -> dict[str, Any]: ...
def ed25519_generate_keypair() -> tuple[str, str]: ...
def jwt_create_eddsa(payload: dict[str, Any], private_key: str) -> str: ...
def jwt_verify_eddsa(
    token: str,
    public_key: str,
    *,
    issuer: str | None = None,
    audience: str | None = None,
    leeway: int = 0,
) -> dict[str, Any]: ...
def sign_value(value: str, secret: str) -> str: ...
def unsign_value(signed: str, secret: str) -> str | None: ...
def random_token_hex(num_bytes: int) -> str: ...
