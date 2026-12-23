# Sadeh `v0.1.3` — API Cheatsheet

## `App` Constructor
```python
App(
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
)
```

## Middleware (`from sadeh.middleware import ...`)
| Middleware | Engine | Signature |
| --- | :---: | --- |
| `cors` | Rust | `cors(origins="*", methods=None, allowed_headers="*", expose_headers=None, allow_credentials=False, max_age=600)` |
| `json_parser` | Rust | `json_parser(limit="10MB", strict=False)` |
| `urlencoded` | Rust | `urlencoded(limit="1MB", max_fields=1000)` |
| `logger` | Rust | `logger(format="dev", skip_paths=None)` (`"dev" \| "tiny" \| "json"`) |
| `security_headers` | Rust | `security_headers(content_type_options=True, frame_options="DENY", referrer_policy="...", dns_prefetch_control="off", content_security_policy="default-src 'self'", permissions_policy="...", hsts_max_age=None, hsts_include_subdomains=True)` |
| `rate_limit` | Rust | `rate_limit(max_requests=100, window="1m", key_header=None, max_tracked_keys=50_000, message="Too Many Requests")` |
| `compress` | Rust | `compress(min_size="1KB", level=6, gzip=True, brotli=True, brotli_quality=4)` |
| `ip_filter` | Rust | `ip_filter(allow=None, deny=None)` |
| `body_limit` | Rust | `body_limit(limit)` |
| `csrf` | Python | `csrf(cookie_name="sadeh_csrf", header_name="X-CSRF-Token", secure=True, same_site="Lax")` |

## Uploads (`from sadeh.uploads import upload`)
- `upload(field, max_size="10MB", allowed_types=None, allowed_extensions=None, destination=None, temp_dir=None, filename="secure", url_prefix=None, required=False)`
- `upload.multiple(field, max_files=10, max_size="10MB", max_total_size=None, ...)`
- `upload.fields([{"name": "avatar", "max_count": 1}, {"name": "docs", "max_count": 3}], ...)`
- Optional: `from sadeh.uploads.s3 import S3Storage` / `from sadeh.uploads.cloudinary import CloudinaryStorage`

## Auth (`from sadeh.auth import ...`)
- `hash_password(password: str) -> str`
- `verify_password(password: str, hashed: str) -> bool`
- `generate_ed25519_keypair() -> tuple[str, str]`
- `jwt.configure(secret=..., algorithm="HS256", private_key=..., public_key=...)`
- `jwt.create(payload, expires="1h", secret=None, private_key=None, algorithm=None, token_type="access", issuer=None, audience=None)`
- `jwt.create_eddsa(payload, expires="1h", private_key=None, ...)`
- `jwt.create_pair(payload, access_expires="15m", refresh_expires="7d", ...)`
- `jwt.verify(token, ...)` / `jwt.verify_eddsa(token, ...)`
- `require_auth(secret=None, cookie_name=None, signed_cookie=False, expected_type="access", issuer=None, audience=None, leeway=0)`
- `require_role(*roles, claim="role")`
- `session(secret=..., store=None, cookie_name="sadeh_sid", ttl="24h", secure=True, http_only=True, same_site="Lax")`

## Validation (`from sadeh.validation import Schema, fields, ValidationError`)
- `fields.string(required=False, min_length=None, max_length=None, pattern=None, trim=False, default=..., nullable=False, choices=None, validator=None)`
- `fields.email(...)`
- `fields.integer(min=None, max=None, ...)` (rejects `bool`)
- `fields.number(min=None, max=None, ...)` (rejects `NaN`/`Infinity`/`bool`)
- `fields.boolean(...)`
- `fields.array(items=None, min_length=None, max_length=None, ...)`
- `fields.object(schema, strip_unknown=True, ...)`
