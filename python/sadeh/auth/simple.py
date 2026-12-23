"""Dead-simple unified `auth` facade wrapping Sadeh's Rust Argon2id & JWT APIs.

Example:
    import os
    from sadeh import App, Request, Response, auth

    app = App()
    auth.setup(secret=os.environ["SADEH_JWT_SECRET"])

    def register(req: Request, res: Response):
        hashed = auth.hash(req.body["password"])
        token = auth.token({"sub": req.body["email"], "role": "user"})
        res.created({"token": token})

    app.get("/me", auth.protect(), lambda req, res: res.ok(req.user))
    app.get("/admin", auth.protect(role="admin"), lambda req, res: res.ok({"admin": True}))
"""

from __future__ import annotations

from typing import TYPE_CHECKING, Any, Awaitable, Callable

from sadeh.auth import (
    AuthError,
    generate_ed25519_keypair,
    hash_password,
    jwt,
    require_auth,
    require_role,
    verify_password,
)

if TYPE_CHECKING:
    from sadeh._core import Request, Response


class _AuthFacade:
    """One-stop, zero-boilerplate authentication helper backed by Rust crypto."""

    def setup(
        self,
        *,
        secret: str | None = None,
        algorithm: str = "HS256",
        private_key: str | None = None,
        public_key: str | None = None,
    ) -> None:
        jwt.configure(
            secret=secret,
            algorithm=algorithm,
            private_key=private_key,
            public_key=public_key,
        )

    def hash(self, password: str) -> str:
        """Hash a password with Rust Argon2id."""
        return hash_password(password)

    def check(self, password: str, hashed: str) -> bool:
        """Verify a plaintext password against an Argon2id hash."""
        return verify_password(password, hashed)

    def keypair(self) -> tuple[str, str]:
        """Generate an Ed25519 keypair `(private_key_b64, public_key_b64)` for EdDSA JWTs."""
        return generate_ed25519_keypair()

    def token(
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
        """Create a signed JWT (`HS256` or `EdDSA`)."""
        return jwt.create(
            payload,
            expires=expires,
            secret=secret,
            private_key=private_key,
            algorithm=algorithm,
            token_type=token_type,
            issuer=issuer,
            audience=audience,
        )

    def tokens(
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
        """Create an `{"access_token": ..., "refresh_token": ...}` pair."""
        return jwt.create_pair(
            payload,
            access_expires=access_expires,
            refresh_expires=refresh_expires,
            secret=secret,
            private_key=private_key,
            algorithm=algorithm,
            issuer=issuer,
            audience=audience,
        )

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
        """Verify a JWT and return its decoded claims."""
        return jwt.verify(
            token,
            secret=secret,
            public_key=public_key,
            algorithm=algorithm,
            expected_type=expected_type,
            issuer=issuer,
            audience=audience,
            leeway=leeway,
        )

    def protect(
        self,
        *,
        role: str | None = None,
        roles: tuple[str, ...] | list[str] | None = None,
        claim: str = "role",
        secret: str | None = None,
        cookie: str | None = None,
        signed_cookie: bool = False,
        expected_type: str | None = "access",
        issuer: str | None = None,
        audience: str | None = None,
        leeway: int = 0,
    ) -> Callable[[Request, Response, Callable[[], Awaitable[Any]]], Awaitable[Any]]:
        """Protect a route with JWT auth and optional role check in a single call."""
        auth_mw = require_auth(
            secret=secret,
            cookie_name=cookie,
            signed_cookie=signed_cookie,
            expected_type=expected_type,
            issuer=issuer,
            audience=audience,
            leeway=leeway,
        )
        allowed: list[str] = []
        if role is not None:
            allowed.append(role)
        if roles is not None:
            allowed.extend(roles)
        if not allowed:
            return auth_mw

        role_mw = require_role(*allowed, claim=claim)

        async def _combined(req: Request, res: Response, next):
            async def _after_auth():
                await role_mw(req, res, next)

            await auth_mw(req, res, _after_auth)

        return _combined

    def ws_auth(self, req: Request) -> dict[str, Any] | None:
        """Drop-in pre-handshake WebSocket JWT auth (`Authorization: Bearer` or `?token=`)."""
        header = req.get("Authorization") or ""
        token = header[7:].strip() if header.startswith("Bearer ") else req.query.get("token")
        if not isinstance(token, str) or not token:
            return None
        try:
            return jwt.verify(token, expected_type="access")
        except AuthError:
            return None


auth = _AuthFacade()

__all__ = ["auth", "AuthError"]
