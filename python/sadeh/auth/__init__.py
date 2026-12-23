"""Authentication, password hashing (Rust Argon2id), JWT, RBAC, and sessions."""

from __future__ import annotations

import os
import threading
import time
from typing import TYPE_CHECKING, Any, Awaitable, Callable, Iterable, Protocol

from sadeh._native import load_native
from sadeh.cookies import unsign_cookie
from sadeh.errors import SadehError
from sadeh.middleware import parse_duration

if TYPE_CHECKING:
    from sadeh._core import Request, Response


class AuthError(SadehError, ValueError):
    """Raised on authentication configuration or token verification errors."""


def hash_password(password: str) -> str:
    """Hash a plaintext password using Rust Argon2id with a CSPRNG salt."""
    return load_native().hash_password(password)


def verify_password(password: str, hashed: str) -> bool:
    """Verify a plaintext password against a Rust Argon2id PHC hash string."""
    return load_native().verify_password(password, hashed)


def generate_ed25519_keypair() -> tuple[str, str]:
    """Generate a Rust CSPRNG Ed25519 keypair `(private_key_b64, public_key_b64)`."""
    return load_native().ed25519_generate_keypair()


class JWTManager:
    """JWT manager backed by Rust (`HS256` HMAC-SHA256 and `EdDSA` Ed25519) with strict `alg` pinning.

    Secrets/keys are NEVER defaulted to a weak hardcoded string: call `jwt.configure(...)`,
    set `SADEH_JWT_SECRET` (or `SADEH_JWT_PRIVATE_KEY` / `SADEH_JWT_PUBLIC_KEY`), or pass
    keys per call.
    """

    def __init__(
        self,
        secret: str | None = None,
        *,
        algorithm: str = "HS256",
        private_key: str | None = None,
        public_key: str | None = None,
    ) -> None:
        self._secret = secret
        self._algorithm = algorithm
        self._private_key = private_key
        self._public_key = public_key

    def configure(
        self,
        *,
        secret: str | None = None,
        algorithm: str | None = None,
        private_key: str | None = None,
        public_key: str | None = None,
    ) -> None:
        if algorithm is not None:
            if algorithm not in {"HS256", "EdDSA"}:
                raise AuthError(f"Unsupported JWT algorithm '{algorithm}' (expected 'HS256' or 'EdDSA')")
            self._algorithm = algorithm
        if secret is not None:
            if len(secret) < 16:
                raise AuthError("JWT secret must be at least 16 characters long")
            self._secret = secret
        if private_key is not None:
            self._private_key = private_key
        if public_key is not None:
            self._public_key = public_key

    def _resolve_secret(self, override: str | None) -> str:
        secret = override if override is not None else (self._secret or os.environ.get("SADEH_JWT_SECRET"))
        if not secret:
            raise AuthError(
                "No JWT secret configured. Call `jwt.configure(secret=...)`, set "
                "`SADEH_JWT_SECRET`, or pass `secret=...`."
            )
        return secret

    def _resolve_private_key(self, override: str | None) -> str:
        key = override if override is not None else (self._private_key or os.environ.get("SADEH_JWT_PRIVATE_KEY"))
        if not key:
            raise AuthError(
                "No Ed25519 private key configured. Call `jwt.configure(private_key=...)`, "
                "set `SADEH_JWT_PRIVATE_KEY`, or pass `private_key=...`."
            )
        return key

    def _resolve_public_key(self, override: str | None) -> str:
        key = override if override is not None else (self._public_key or os.environ.get("SADEH_JWT_PUBLIC_KEY"))
        if not key:
            raise AuthError(
                "No Ed25519 public key configured. Call `jwt.configure(public_key=...)`, "
                "set `SADEH_JWT_PUBLIC_KEY`, or pass `public_key=...`."
            )
        return key

    def _build_claims(
        self,
        payload: dict[str, Any],
        *,
        expires: int | float | str | None,
        token_type: str | None,
        issuer: str | None,
        audience: str | list[str] | None,
    ) -> dict[str, Any]:
        if not isinstance(payload, dict):
            raise TypeError("JWT payload must be a dict")
        now = int(time.time())
        claims = dict(payload)
        claims.setdefault("iat", now)
        if expires is not None:
            ttl_secs = int(parse_duration(expires, "expires"))
            claims["exp"] = now + ttl_secs
        if token_type is not None:
            claims.setdefault("type", token_type)
        if issuer is not None:
            claims.setdefault("iss", issuer)
        if audience is not None:
            claims.setdefault("aud", audience)
        return claims

    def create(
        self,
        payload: dict[str, Any],
        *,
        expires: int | float | str | None = "1h",
        secret: str | None = None,
        private_key: str | None = None,
        algorithm: str | None = None,
        token_type: str | None = "access",
        issuer: str | None = None,
        audience: str | list[str] | None = None,
    ) -> str:
        alg = algorithm or self._algorithm
        if alg == "EdDSA":
            return self.create_eddsa(
                payload,
                expires=expires,
                private_key=private_key,
                token_type=token_type,
                issuer=issuer,
                audience=audience,
            )
        if alg != "HS256":
            raise AuthError(f"Unsupported JWT algorithm '{alg}' (expected 'HS256' or 'EdDSA')")
        key = self._resolve_secret(secret)
        claims = self._build_claims(
            payload,
            expires=expires,
            token_type=token_type,
            issuer=issuer,
            audience=audience,
        )
        return load_native().jwt_create(claims, key)

    def create_eddsa(
        self,
        payload: dict[str, Any],
        *,
        expires: int | float | str | None = "1h",
        private_key: str | None = None,
        token_type: str | None = "access",
        issuer: str | None = None,
        audience: str | list[str] | None = None,
    ) -> str:
        key = self._resolve_private_key(private_key)
        claims = self._build_claims(
            payload,
            expires=expires,
            token_type=token_type,
            issuer=issuer,
            audience=audience,
        )
        return load_native().jwt_create_eddsa(claims, key)

    def create_pair(
        self,
        payload: dict[str, Any],
        *,
        access_expires: int | float | str = "15m",
        refresh_expires: int | float | str = "7d",
        secret: str | None = None,
        private_key: str | None = None,
        algorithm: str | None = None,
        issuer: str | None = None,
        audience: str | list[str] | None = None,
    ) -> dict[str, str]:
        return {
            "access_token": self.create(
                payload,
                expires=access_expires,
                secret=secret,
                private_key=private_key,
                algorithm=algorithm,
                token_type="access",
                issuer=issuer,
                audience=audience,
            ),
            "refresh_token": self.create(
                payload,
                expires=refresh_expires,
                secret=secret,
                private_key=private_key,
                algorithm=algorithm,
                token_type="refresh",
                issuer=issuer,
                audience=audience,
            ),
        }

    def verify(
        self,
        token: str,
        *,
        secret: str | None = None,
        public_key: str | None = None,
        algorithm: str | None = None,
        expected_type: str | None = None,
        issuer: str | None = None,
        audience: str | None = None,
        leeway: int = 0,
    ) -> dict[str, Any]:
        alg = algorithm or self._algorithm
        if alg == "EdDSA":
            return self.verify_eddsa(
                token,
                public_key=public_key,
                expected_type=expected_type,
                issuer=issuer,
                audience=audience,
                leeway=leeway,
            )
        if alg != "HS256":
            raise AuthError(f"Unsupported JWT algorithm '{alg}' (expected 'HS256' or 'EdDSA')")
        if not isinstance(token, str) or not token:
            raise AuthError("JWT token must be a non-empty string")
        key = self._resolve_secret(secret)
        try:
            claims = load_native().jwt_verify(
                token,
                key,
                issuer=issuer,
                audience=audience,
                leeway=int(leeway),
            )
        except ValueError as exc:
            raise AuthError(str(exc)) from exc
        if expected_type is not None and claims.get("type") != expected_type:
            raise AuthError(f"Expected JWT token type '{expected_type}'")
        return claims

    def verify_eddsa(
        self,
        token: str,
        *,
        public_key: str | None = None,
        expected_type: str | None = None,
        issuer: str | None = None,
        audience: str | None = None,
        leeway: int = 0,
    ) -> dict[str, Any]:
        if not isinstance(token, str) or not token:
            raise AuthError("JWT token must be a non-empty string")
        key = self._resolve_public_key(public_key)
        try:
            claims = load_native().jwt_verify_eddsa(
                token,
                key,
                issuer=issuer,
                audience=audience,
                leeway=int(leeway),
            )
        except ValueError as exc:
            raise AuthError(str(exc)) from exc
        if expected_type is not None and claims.get("type") != expected_type:
            raise AuthError(f"Expected JWT token type '{expected_type}'")
        return claims


jwt = JWTManager()


def require_auth(
    *,
    secret: str | None = None,
    cookie_name: str | None = None,
    signed_cookie: bool = False,
    expected_type: str | None = "access",
    issuer: str | None = None,
    audience: str | None = None,
    leeway: int = 0,
) -> Callable[[Request, Response, Callable[[], Awaitable[Any]]], Awaitable[Any]]:
    """Middleware verifying a Bearer JWT (or auth cookie) and attaching `req.user`."""

    async def _auth_middleware(req, res, next):
        token: str | None = None
        auth_header = req.get("Authorization")
        if auth_header and auth_header.startswith("Bearer "):
            token = auth_header[7:].strip()
        elif cookie_name:
            raw_cookie = req.cookies.get(cookie_name)
            if raw_cookie:
                if signed_cookie:
                    key = jwt._resolve_secret(secret)
                    token = unsign_cookie(raw_cookie, key)
                else:
                    token = raw_cookie

        if not token:
            return res.status(401).json({"error": "Authentication required"})

        try:
            payload = jwt.verify(
                token,
                secret=secret,
                expected_type=expected_type,
                issuer=issuer,
                audience=audience,
                leeway=leeway,
            )
        except AuthError as exc:
            return res.status(401).json({"error": str(exc)})

        req.user = payload
        await next()

    return _auth_middleware


def require_role(
    *roles: str, claim: str = "role"
) -> Callable[[Request, Response, Callable[[], Awaitable[Any]]], Awaitable[Any]]:
    """RBAC middleware requiring `req.user` to possess at least one allowed role."""
    allowed = frozenset(roles)
    if not allowed:
        raise ValueError("require_role() requires at least one role")

    async def _role_middleware(req, res, next):
        user = req.user
        if not isinstance(user, dict):
            return res.status(401).json({"error": "Authentication required"})
        actual = user.get(claim)
        matched = False
        if isinstance(actual, str):
            matched = actual in allowed
        elif isinstance(actual, Iterable):
            matched = any(r in allowed for r in actual)
        if not matched:
            return res.status(403).json({"error": "Forbidden: insufficient role"})
        await next()

    return _role_middleware


class SessionStore(Protocol):
    """Protocol for server-side session stores (in-memory dev or Redis/DB prod)."""

    def get(self, session_id: str) -> dict[str, Any] | None: ...
    def set(self, session_id: str, data: dict[str, Any], ttl_secs: float) -> None: ...
    def delete(self, session_id: str) -> None: ...


class InMemorySessionStore:
    """Thread-safe in-memory TTL session store (single-process, non-persistent)."""

    def __init__(self, max_sessions: int = 10_000) -> None:
        self._max_sessions = max_sessions
        self._lock = threading.RLock()
        self._data: dict[str, tuple[dict[str, Any], float]] = {}

    def get(self, session_id: str) -> dict[str, Any] | None:
        now = time.monotonic()
        with self._lock:
            entry = self._data.get(session_id)
            if entry is None:
                return None
            payload, exp = entry
            if now >= exp:
                self._data.pop(session_id, None)
                return None
            return dict(payload)

    def set(self, session_id: str, data: dict[str, Any], ttl_secs: float) -> None:
        now = time.monotonic()
        with self._lock:
            if len(self._data) >= self._max_sessions and session_id not in self._data:
                expired = [k for k, (_, exp) in self._data.items() if now >= exp]
                for k in expired:
                    self._data.pop(k, None)
                if len(self._data) >= self._max_sessions:
                    oldest = next(iter(self._data))
                    self._data.pop(oldest, None)
            self._data[session_id] = (dict(data), now + ttl_secs)

    def delete(self, session_id: str) -> None:
        with self._lock:
            self._data.pop(session_id, None)


def session(
    *,
    secret: str,
    store: SessionStore | None = None,
    cookie_name: str = "sadeh_sid",
    ttl: int | float | str = "24h",
    secure: bool = True,
    http_only: bool = True,
    same_site: str = "Lax",
):
    """Signed `HttpOnly` cookie session middleware backed by a server-side store.

    Attaches a mutable dict to `req.user` (under key `"session"`) or exposes helpers via
    `save_session(res, data)` and `destroy_session(req, res)`. Note: default
    `InMemorySessionStore` is non-persistent across restarts and single-process only.
    """
    if not secret or len(secret) < 16:
        raise AuthError("session secret must be at least 16 characters long")
    ttl_secs = parse_duration(ttl, "ttl")
    backing = store if store is not None else InMemorySessionStore()

    async def _session_middleware(req, res, next):
        raw = req.cookies.get(cookie_name)
        sid = unsign_cookie(raw, secret) if raw else None
        data = backing.get(sid) if sid else None
        if data is not None:
            req.user = {"session_id": sid, "session": data}
        await next()

    def create(res, data: dict[str, Any]) -> str:
        sid = load_native().random_token_hex(32)
        backing.set(sid, data, ttl_secs)
        res.cookie(
            cookie_name,
            sid,
            max_age=int(ttl_secs),
            secure=secure,
            http_only=http_only,
            same_site=same_site,
            signed=True,
            secret=secret,
        )
        return sid

    def destroy(req, res) -> None:
        raw = req.cookies.get(cookie_name)
        sid = unsign_cookie(raw, secret) if raw else None
        if sid:
            backing.delete(sid)
        res.clear_cookie(
            cookie_name,
            secure=secure,
            http_only=http_only,
            same_site=same_site,
        )

    _session_middleware.create = create  # type: ignore[attr-defined]
    _session_middleware.destroy = destroy  # type: ignore[attr-defined]
    _session_middleware.store = backing  # type: ignore[attr-defined]
    return _session_middleware


__all__ = [
    "AuthError",
    "JWTManager",
    "jwt",
    "generate_ed25519_keypair",
    "hash_password",
    "verify_password",
    "require_auth",
    "require_role",
    "SessionStore",
    "InMemorySessionStore",
    "session",
    "auth",
    "oauth",
]

from sadeh.auth.oauth import oauth  # noqa: E402
from sadeh.auth.simple import auth  # noqa: E402
