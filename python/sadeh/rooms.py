"""Simple event-based WebSocket rooms with zero decorators and zero loop boilerplate.

Example:
    from sadeh import App, RoomSocket

    app = App()
    chat = app.room("/ws/:room")

    chat.on("join", lambda ws: ws.emit({"joined": ws.user}))
    chat.on("message", lambda ws, msg: ws.emit({"from": ws.user, "msg": msg}))
"""

from __future__ import annotations

import asyncio
import inspect
import json
from typing import TYPE_CHECKING, Any, Callable

if TYPE_CHECKING:
    from sadeh._core import Request, WebSocket


class RoomSocket:
    """Ergonomic wrapper around `WebSocket` scoped to an active room."""

    def __init__(self, raw: WebSocket, room: str) -> None:
        self.raw = raw
        self.room = room

    @property
    def id(self) -> int:
        return self.raw.id

    @property
    def path(self) -> str:
        return self.raw.path

    @property
    def url(self) -> str:
        return self.raw.url

    @property
    def ip(self) -> str:
        return self.raw.ip

    @property
    def params(self) -> dict[str, str]:
        return self.raw.params

    @property
    def query(self) -> dict[str, str | list[str]]:
        return self.raw.query

    @property
    def headers(self) -> dict[str, str]:
        return self.raw.headers

    @property
    def cookies(self) -> dict[str, str]:
        return self.raw.cookies

    @property
    def closed(self) -> bool:
        return self.raw.closed

    @property
    def user(self) -> Any:
        return self.raw.user

    @user.setter
    def user(self, value: Any) -> None:
        self.raw.user = value

    def join(self, room: str) -> None:
        self.raw.join(room)
        self.room = room

    def leave(self, room: str | None = None) -> None:
        self.raw.leave(room or self.room)

    def emit(
        self,
        data: Any,
        *,
        event: str | None = None,
        to: str | None = None,
        exclude_self: bool = False,
    ) -> int:
        """Broadcast to the current room (or `to=`). Works cleanly from sync or async code."""
        target = self.room if to is None else to
        payload: Any = {"event": event, "data": data} if event is not None else data
        if isinstance(payload, (bytes, bytearray)):
            return self.raw.broadcast(payload, room=target, exclude_self=exclude_self)
        if isinstance(payload, str):
            return self.raw.broadcast(payload, room=target, exclude_self=exclude_self)
        return self.raw.broadcast_json(payload, room=target, exclude_self=exclude_self)

    def emit_all(
        self,
        data: Any,
        *,
        event: str | None = None,
        exclude_self: bool = False,
    ) -> int:
        """Broadcast to every connected client across all rooms."""
        payload: Any = {"event": event, "data": data} if event is not None else data
        if isinstance(payload, (bytes, bytearray, str)):
            return self.raw.broadcast(payload, room=None, exclude_self=exclude_self)
        return self.raw.broadcast_json(payload, room=None, exclude_self=exclude_self)

    async def reply(self, data: Any, *, event: str | None = None) -> None:
        """Send a message back only to this client."""
        payload: Any = {"event": event, "data": data} if event is not None else data
        if isinstance(payload, (bytes, bytearray)):
            await self.raw.send_bytes(bytes(payload))
        elif isinstance(payload, str):
            await self.raw.send_text(payload)
        else:
            await self.raw.send_json(payload)

    async def close(self, code: int = 1000, reason: str | None = None) -> None:
        await self.raw.close(code, reason)


async def _invoke_event(fn: Callable[..., Any], *args: Any) -> Any:
    res = fn(*args)
    if inspect.isawaitable(res):
        return await res
    return res


class Room:
    """Declarative, decorator-free WebSocket room registered via `app.room(path)`."""

    def __init__(
        self,
        path: str,
        *,
        room_param: str = "room",
        default_room: str = "general",
        auth: Callable[[Request], Any] | None = None,
    ) -> None:
        self.path = path
        self.room_param = room_param
        self.default_room = default_room
        self.auth = auth
        self._handlers: dict[str, list[Callable[..., Any]]] = {}

    def on(self, event: str, handler: Callable[..., Any]) -> Room:
        """Attach a sync or async handler for `'join'`, `'leave'`, `'message'`, or any custom event."""
        if not isinstance(event, str) or not event:
            raise ValueError("event name must be a non-empty string")
        if not callable(handler):
            raise TypeError(f"room event handler must be callable (got {type(handler).__name__})")
        self._handlers.setdefault(event, []).append(handler)
        return self

    def _build_ws_handler(self):
        async def _ws_entry(raw_ws: WebSocket) -> None:
            room_name = raw_ws.params.get(self.room_param) or self.default_room
            sock = RoomSocket(raw_ws, room_name)
            raw_ws.join(room_name)
            try:
                for fn in self._handlers.get("join", ()):
                    await _invoke_event(fn, sock)

                while True:
                    frame = await raw_ws.receive()
                    ftype = frame.get("type")
                    if ftype == "close":
                        break
                    if ftype == "bytes":
                        payload: Any = frame.get("data", b"")
                        event_name = "binary" if "binary" in self._handlers else "message"
                    else:
                        text = frame.get("data", "")
                        parsed: Any = text
                        if isinstance(text, str) and text.startswith(("{", "[")):
                            try:
                                parsed = json.loads(text)
                            except ValueError:
                                parsed = text
                        if (
                            isinstance(parsed, dict)
                            and isinstance(parsed.get("event"), str)
                            and parsed["event"] in self._handlers
                        ):
                            event_name = parsed["event"]
                            payload = parsed.get("data")
                        else:
                            event_name = "message"
                            payload = parsed

                    for fn in self._handlers.get(event_name, ()):
                        await _invoke_event(fn, sock, payload)
            except asyncio.CancelledError:
                raise
            finally:
                for fn in self._handlers.get("leave", ()):
                    try:
                        await _invoke_event(fn, sock)
                    except Exception:
                        pass
                raw_ws.leave(sock.room)

        return _ws_entry


__all__ = ["Room", "RoomSocket"]
