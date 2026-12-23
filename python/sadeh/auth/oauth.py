"""Universal, zero-dependency OAuth 2.0 / OIDC helper with PKCE (S256) & CSRF state cookies.

Works with Google, GitHub, Discord, Microsoft, GitLab, Spotify, Slack, LinkedIn, Twitch,
Facebook, Twitter/X, any OpenID Connect issuer (`oauth.openid`), or any custom OAuth 2.0
provider (`oauth.provider`).

Example:
    import os
    from sadeh import App, Request, Response, auth, oauth

    app = App()
    auth.setup(secret=os.environ["SADEH_JWT_SECRET"])

    async def on_login(user: dict, req: Request, res: Response):
        token = auth.token({"sub": user["id"], "email": user["email"]})
        res.ok({"user": user, "token": token})

    oauth.google(
        app,
        client_id=os.environ["GOOGLE_CLIENT_ID"],
        client_secret=os.environ["GOOGLE_CLIENT_SECRET"],
        redirect_uri="http://127.0.0.1:3000/auth/google/callback",
        on_success=on_login,
    )
"""

from __future__ import annotations

import asyncio
import base64
import hashlib
import hmac
import inspect
import json
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any, Callable

from sadeh._native import load_native

if TYPE_CHECKING:
    from sadeh._core import Request, Response
    from sadeh.app import App

HttpFn = Callable[[str, str, dict[str, str], bytes | None], tuple[int, dict[str, Any]]]


@dataclass(frozen=True, slots=True)
class OAuthPreset:
    authorize_url: str
    token_url: str
    userinfo_url: str
    scopes: tuple[str, ...]
    pkce: bool = True
    extra_auth_params: tuple[tuple[str, str], ...] = ()
    use_basic_auth: bool = False


_PRESETS: dict[str, OAuthPreset] = {
    "google": OAuthPreset(
        authorize_url="https://accounts.google.com/o/oauth2/v2/auth",
        token_url="https://oauth2.googleapis.com/token",
        userinfo_url="https://openidconnect.googleapis.com/v1/userinfo",
        scopes=("openid", "email", "profile"),
        pkce=True,
    ),
    "github": OAuthPreset(
        authorize_url="https://github.com/login/oauth/authorize",
        token_url="https://github.com/login/oauth/access_token",
        userinfo_url="https://api.github.com/user",
        scopes=("read:user", "user:email"),
        pkce=True,
    ),
    "discord": OAuthPreset(
        authorize_url="https://discord.com/api/oauth2/authorize",
        token_url="https://discord.com/api/oauth2/token",
        userinfo_url="https://discord.com/api/users/@me",
        scopes=("identify", "email"),
        pkce=True,
    ),
    "gitlab": OAuthPreset(
        authorize_url="https://gitlab.com/oauth/authorize",
        token_url="https://gitlab.com/oauth/token",
        userinfo_url="https://gitlab.com/api/v4/user",
        scopes=("read_user",),
        pkce=True,
    ),
    "spotify": OAuthPreset(
        authorize_url="https://accounts.spotify.com/authorize",
        token_url="https://accounts.spotify.com/api/token",
        userinfo_url="https://api.spotify.com/v1/me",
        scopes=("user-read-email", "user-read-private"),
        pkce=True,
        use_basic_auth=True,
    ),
    "slack": OAuthPreset(
        authorize_url="https://slack.com/openid/connect/authorize",
        token_url="https://slack.com/api/openid.connect.token",
        userinfo_url="https://slack.com/api/openid.connect.userInfo",
        scopes=("openid", "email", "profile"),
        pkce=False,
    ),
    "linkedin": OAuthPreset(
        authorize_url="https://www.linkedin.com/oauth/v2/authorization",
        token_url="https://www.linkedin.com/oauth/v2/accessToken",
        userinfo_url="https://api.linkedin.com/v2/userinfo",
        scopes=("openid", "profile", "email"),
        pkce=False,
    ),
    "twitch": OAuthPreset(
        authorize_url="https://id.twitch.tv/oauth2/authorize",
        token_url="https://id.twitch.tv/oauth2/token",
        userinfo_url="https://api.twitch.tv/helix/users",
        scopes=("user:read:email",),
        pkce=False,
    ),
    "facebook": OAuthPreset(
        authorize_url="https://www.facebook.com/v19.0/dialog/oauth",
        token_url="https://graph.facebook.com/v19.0/oauth/access_token",
        userinfo_url="https://graph.facebook.com/me?fields=id,name,email,picture",
        scopes=("email", "public_profile"),
        pkce=False,
    ),
    "twitter": OAuthPreset(
        authorize_url="https://twitter.com/i/oauth2/authorize",
        token_url="https://api.twitter.com/2/oauth2/token",
        userinfo_url="https://api.twitter.com/2/users/me?user.fields=profile_image_url,username",
        scopes=("users.read", "tweet.read"),
        pkce=True,
        use_basic_auth=True,
    ),
}


def _default_http(
    method: str,
    url: str,
    headers: dict[str, str],
    body: bytes | None,
) -> tuple[int, dict[str, Any]]:
    req = urllib.request.Request(url, data=body, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=15) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            return resp.status, json.loads(raw) if raw else {}
    except urllib.error.HTTPError as exc:
        raw = exc.read().decode("utf-8", errors="replace")
        try:
            payload = json.loads(raw) if raw else {"error": str(exc)}
        except ValueError:
            payload = {"error": raw or str(exc)}
        return exc.code, payload


def _pkce_pair() -> tuple[str, str]:
    verifier_bytes = bytes.fromhex(load_native().random_token_hex(32))
    verifier = base64.urlsafe_b64encode(verifier_bytes).rstrip(b"=").decode("ascii")
    digest = hashlib.sha256(verifier.encode("ascii")).digest()
    challenge = base64.urlsafe_b64encode(digest).rstrip(b"=").decode("ascii")
    return verifier, challenge


def normalize_user(
    provider: str,
    profile: dict[str, Any],
    tokens: dict[str, Any],
) -> dict[str, Any]:
    """Normalize diverse OAuth/OIDC user profiles into a single predictable dict."""
    raw = profile
    if provider == "twitch" and isinstance(profile.get("data"), list) and profile["data"]:
        raw = profile["data"][0]
    elif provider == "twitter" and isinstance(profile.get("data"), dict):
        raw = profile["data"]

    avatar = (
        raw.get("picture")
        or raw.get("avatar_url")
        or raw.get("profile_image_url")
        or (
            f"https://cdn.discordapp.com/avatars/{raw['id']}/{raw['avatar']}.png"
            if provider == "discord" and raw.get("id") and raw.get("avatar")
            else None
        )
    )
    if isinstance(avatar, dict):
        avatar = avatar.get("data", {}).get("url")
    if not avatar and isinstance(raw.get("images"), list) and raw["images"]:
        avatar = raw["images"][0].get("url")

    uid = raw.get("sub") or raw.get("id") or raw.get("user_id")
    name = (
        raw.get("name")
        or raw.get("display_name")
        or raw.get("global_name")
        or raw.get("username")
        or raw.get("login")
    )
    return {
        "provider": provider,
        "id": str(uid) if uid is not None else None,
        "email": raw.get("email"),
        "name": name,
        "avatar": avatar,
        "raw": profile,
        "tokens": tokens,
    }


def _register_oauth(
    app: App,
    name: str,
    *,
    client_id: str,
    client_secret: str,
    authorize_url: str,
    token_url: str,
    userinfo_url: str | None,
    scopes: list[str] | tuple[str, ...],
    redirect_uri: str,
    on_success: Callable[..., Any],
    on_error: Callable[..., Any] | None = None,
    login_path: str | None = None,
    callback_path: str | None = None,
    pkce: bool = True,
    use_basic_auth: bool = False,
    extra_auth_params: dict[str, str] | tuple[tuple[str, str], ...] | None = None,
    cookie_secure: bool | None = None,
    http_fn: HttpFn | None = None,
) -> App:
    if not client_id or not client_secret:
        raise ValueError(f"OAuth provider '{name}' requires non-empty client_id and client_secret")
    if not callable(on_success):
        raise TypeError("on_success must be callable")

    transport = http_fn or _default_http
    secure_cookie = redirect_uri.startswith("https://") if cookie_secure is None else bool(cookie_secure)
    start_route = login_path or f"/auth/{name}"
    cb_route = callback_path or urllib.parse.urlparse(redirect_uri).path or f"/auth/{name}/callback"
    state_cookie = f"sadeh_oauth_state_{name}"
    pkce_cookie = f"sadeh_oauth_pkce_{name}"

    async def _fail(err_msg: str, req: Request, res: Response) -> Any:
        if on_error is not None:
            out = on_error(err_msg, req, res)
            if inspect.isawaitable(out):
                return await out
            return out
        res.error(400, err_msg)

    def _start(req: Request, res: Response):
        state = load_native().random_token_hex(24)
        params: dict[str, str] = {
            "client_id": client_id,
            "redirect_uri": redirect_uri,
            "response_type": "code",
            "scope": " ".join(scopes),
            "state": state,
        }
        if extra_auth_params:
            params.update(dict(extra_auth_params))

        res.cookie(
            state_cookie,
            state,
            max_age=600,
            secure=secure_cookie,
            http_only=True,
            same_site="Lax",
        )
        if pkce:
            verifier, challenge = _pkce_pair()
            params["code_challenge"] = challenge
            params["code_challenge_method"] = "S256"
            res.cookie(
                pkce_cookie,
                verifier,
                max_age=600,
                secure=secure_cookie,
                http_only=True,
                same_site="Lax",
            )
        target = f"{authorize_url}?{urllib.parse.urlencode(params)}"
        res.redirect(target, status=302)

    async def _callback(req: Request, res: Response):
        err = req.query.get("error")
        if err:
            desc = req.query.get("error_description") or str(err)
            return await _fail(f"OAuth error: {desc}", req, res)

        code = req.query.get("code")
        state = req.query.get("state")
        saved_state = req.cookies.get(state_cookie)
        verifier = req.cookies.get(pkce_cookie) if pkce else None

        # Always clear single-use CSRF/PKCE cookies.
        res.clear_cookie(state_cookie, secure=secure_cookie, http_only=True, same_site="Lax")
        if pkce:
            res.clear_cookie(pkce_cookie, secure=secure_cookie, http_only=True, same_site="Lax")

        if (
            not isinstance(code, str)
            or not code
            or not isinstance(state, str)
            or not isinstance(saved_state, str)
            or not hmac.compare_digest(state.encode("utf-8"), saved_state.encode("utf-8"))
        ):
            return await _fail("Invalid OAuth state or missing authorization code", req, res)

        form_data: dict[str, str] = {
            "grant_type": "authorization_code",
            "code": code,
            "redirect_uri": redirect_uri,
        }
        headers = {
            "Accept": "application/json",
            "Content-Type": "application/x-www-form-urlencoded",
            "User-Agent": "Sadeh-OAuth/0.1",
        }
        if use_basic_auth:
            basic = base64.b64encode(f"{client_id}:{client_secret}".encode("utf-8")).decode("ascii")
            headers["Authorization"] = f"Basic {basic}"
        else:
            form_data["client_id"] = client_id
            form_data["client_secret"] = client_secret
        if verifier:
            form_data["code_verifier"] = verifier

        body = urllib.parse.urlencode(form_data).encode("utf-8")
        status, tokens = await asyncio.to_thread(transport, "POST", token_url, headers, body)
        if status >= 400 or "access_token" not in tokens:
            msg = tokens.get("error_description") or tokens.get("error") or "Token exchange failed"
            return await _fail(str(msg), req, res)

        profile: dict[str, Any] = {}
        if userinfo_url:
            info_headers = {
                "Authorization": f"Bearer {tokens['access_token']}",
                "Accept": "application/json",
                "User-Agent": "Sadeh-OAuth/0.1",
            }
            if name == "twitch":
                info_headers["Client-Id"] = client_id
            u_status, u_data = await asyncio.to_thread(transport, "GET", userinfo_url, info_headers, None)
            if u_status >= 400:
                return await _fail("Failed to fetch OAuth user profile", req, res)
            profile = u_data

            # GitHub keeps private emails on a separate endpoint.
            if name == "github" and not profile.get("email"):
                e_status, emails = await asyncio.to_thread(
                    transport,
                    "GET",
                    "https://api.github.com/user/emails",
                    info_headers,
                    None,
                )
                if e_status < 400 and isinstance(emails, list):
                    primary = next(
                        (e.get("email") for e in emails if isinstance(e, dict) and e.get("primary") and e.get("verified")),
                        None,
                    ) or next(
                        (e.get("email") for e in emails if isinstance(e, dict) and e.get("email")),
                        None,
                    )
                    if primary:
                        profile["email"] = primary

        user = normalize_user(name, profile, tokens)
        result = on_success(user, req, res)
        if inspect.isawaitable(result):
            await result

    app.get(start_route, _start, summary=f"Start {name} OAuth login")
    app.get(cb_route, _callback, summary=f"{name} OAuth callback")
    return app


class _OAuthNamespace:
    """Universal OAuth 2.0 / OIDC registration namespace (`oauth.google`, `oauth.github`, `oauth.provider`, ...)."""

    def provider(
        self,
        app: App,
        name: str,
        *,
        client_id: str,
        client_secret: str,
        authorize_url: str,
        token_url: str,
        userinfo_url: str | None = None,
        scopes: list[str] | tuple[str, ...] = ("openid", "email", "profile"),
        redirect_uri: str,
        on_success: Callable[..., Any],
        on_error: Callable[..., Any] | None = None,
        login_path: str | None = None,
        callback_path: str | None = None,
        pkce: bool = True,
        use_basic_auth: bool = False,
        extra_auth_params: dict[str, str] | None = None,
        cookie_secure: bool | None = None,
        http_fn: HttpFn | None = None,
    ) -> App:
        return _register_oauth(
            app,
            name,
            client_id=client_id,
            client_secret=client_secret,
            authorize_url=authorize_url,
            token_url=token_url,
            userinfo_url=userinfo_url,
            scopes=scopes,
            redirect_uri=redirect_uri,
            on_success=on_success,
            on_error=on_error,
            login_path=login_path,
            callback_path=callback_path,
            pkce=pkce,
            use_basic_auth=use_basic_auth,
            extra_auth_params=extra_auth_params,
            cookie_secure=cookie_secure,
            http_fn=http_fn,
        )

    def _from_preset(
        self,
        preset_name: str,
        app: App,
        *,
        client_id: str,
        client_secret: str,
        redirect_uri: str,
        on_success: Callable[..., Any],
        scopes: list[str] | tuple[str, ...] | None = None,
        on_error: Callable[..., Any] | None = None,
        login_path: str | None = None,
        callback_path: str | None = None,
        extra_auth_params: dict[str, str] | None = None,
        cookie_secure: bool | None = None,
        http_fn: HttpFn | None = None,
    ) -> App:
        preset = _PRESETS[preset_name]
        merged_extra = dict(preset.extra_auth_params)
        if extra_auth_params:
            merged_extra.update(extra_auth_params)
        return _register_oauth(
            app,
            preset_name,
            client_id=client_id,
            client_secret=client_secret,
            authorize_url=preset.authorize_url,
            token_url=preset.token_url,
            userinfo_url=preset.userinfo_url,
            scopes=scopes if scopes is not None else preset.scopes,
            redirect_uri=redirect_uri,
            on_success=on_success,
            on_error=on_error,
            login_path=login_path,
            callback_path=callback_path,
            pkce=preset.pkce,
            use_basic_auth=preset.use_basic_auth,
            extra_auth_params=merged_extra or None,
            cookie_secure=cookie_secure,
            http_fn=http_fn,
        )

    def google(self, app: App, **kwargs: Any) -> App:
        return self._from_preset("google", app, **kwargs)

    def github(self, app: App, **kwargs: Any) -> App:
        return self._from_preset("github", app, **kwargs)

    def discord(self, app: App, **kwargs: Any) -> App:
        return self._from_preset("discord", app, **kwargs)

    def gitlab(self, app: App, **kwargs: Any) -> App:
        return self._from_preset("gitlab", app, **kwargs)

    def spotify(self, app: App, **kwargs: Any) -> App:
        return self._from_preset("spotify", app, **kwargs)

    def slack(self, app: App, **kwargs: Any) -> App:
        return self._from_preset("slack", app, **kwargs)

    def linkedin(self, app: App, **kwargs: Any) -> App:
        return self._from_preset("linkedin", app, **kwargs)

    def twitch(self, app: App, **kwargs: Any) -> App:
        return self._from_preset("twitch", app, **kwargs)

    def facebook(self, app: App, **kwargs: Any) -> App:
        return self._from_preset("facebook", app, **kwargs)

    def twitter(self, app: App, **kwargs: Any) -> App:
        return self._from_preset("twitter", app, **kwargs)

    def microsoft(self, app: App, *, tenant: str = "common", **kwargs: Any) -> App:
        base = f"https://login.microsoftonline.com/{tenant}/oauth2/v2.0"
        return _register_oauth(
            app,
            "microsoft",
            authorize_url=f"{base}/authorize",
            token_url=f"{base}/token",
            userinfo_url="https://graph.microsoft.com/oidc/userinfo",
            scopes=kwargs.pop("scopes", ("openid", "email", "profile")),
            pkce=True,
            **kwargs,
        )

    def openid(
        self,
        app: App,
        name: str,
        *,
        issuer: str,
        client_id: str,
        client_secret: str,
        redirect_uri: str,
        on_success: Callable[..., Any],
        scopes: list[str] | tuple[str, ...] = ("openid", "email", "profile"),
        on_error: Callable[..., Any] | None = None,
        login_path: str | None = None,
        callback_path: str | None = None,
        cookie_secure: bool | None = None,
        http_fn: HttpFn | None = None,
    ) -> App:
        """Auto-discover any OpenID Connect provider via `/.well-known/openid-configuration`."""
        transport = http_fn or _default_http
        well_known = f"{issuer.rstrip('/')}/.well-known/openid-configuration"
        status, meta = transport("GET", well_known, {"Accept": "application/json"}, None)
        if status >= 400 or "authorization_endpoint" not in meta or "token_endpoint" not in meta:
            raise ValueError(f"Failed to discover OIDC metadata at {well_known}")
        return _register_oauth(
            app,
            name,
            client_id=client_id,
            client_secret=client_secret,
            authorize_url=meta["authorization_endpoint"],
            token_url=meta["token_endpoint"],
            userinfo_url=meta.get("userinfo_endpoint"),
            scopes=scopes,
            redirect_uri=redirect_uri,
            on_success=on_success,
            on_error=on_error,
            login_path=login_path,
            callback_path=callback_path,
            pkce=True,
            cookie_secure=cookie_secure,
            http_fn=http_fn,
        )


oauth = _OAuthNamespace()

__all__ = ["oauth", "normalize_user", "OAuthPreset"]
