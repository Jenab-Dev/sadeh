"""Full real-world REST API example built with Sadeh (zero decorators).

Demonstrates:
- `SQLiteDatabase` (WAL mode, parameterized queries)
- `Schema` + `fields` validation
- Rust Argon2id password hashing & JWT auth (`HS256` or `EdDSA`)
- RBAC (`require_role`)
- Rust-native middleware: `security_headers`, `cors`, `rate_limit`, `compress`, `json_parser`, `logger`
- Modular `Router`, custom `on_error`, lifecycle hooks, `/metrics`, `/openapi.json`
"""

from __future__ import annotations

import os
import secrets
import time
from pathlib import Path

from sadeh import App, Router
from sadeh.auth import hash_password, jwt, require_auth, require_role, verify_password
from sadeh.db import SQLiteDatabase
from sadeh.middleware import (
    compress,
    cors,
    json_parser,
    logger,
    rate_limit,
    security_headers,
)
from sadeh.validation import Schema, ValidationError, fields

register_schema = Schema(
    {
        "email": fields.email(required=True),
        "password": fields.string(required=True, min_length=8, max_length=128),
        "name": fields.string(required=True, min_length=2, max_length=80, trim=True),
    }
)

login_schema = Schema(
    {
        "email": fields.email(required=True),
        "password": fields.string(required=True, min_length=1),
    }
)

create_item_schema = Schema(
    {
        "title": fields.string(required=True, min_length=1, max_length=140, trim=True),
        "done": fields.boolean(default=False),
    }
)


def create_app(db_path: str | Path = "sadeh_rest_example.db") -> tuple[App, SQLiteDatabase]:
    secret = os.environ.get("SADEH_JWT_SECRET") or secrets.token_urlsafe(32)
    jwt.configure(secret=secret)

    db = SQLiteDatabase(db_path)
    db.execute(
        """
        CREATE TABLE IF NOT EXISTS users (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            email TEXT UNIQUE NOT NULL,
            name TEXT NOT NULL,
            role TEXT NOT NULL DEFAULT 'user',
            password_hash TEXT NOT NULL,
            created_at INTEGER NOT NULL
        )
        """
    )
    db.execute(
        """
        CREATE TABLE IF NOT EXISTS items (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            owner_id INTEGER NOT NULL,
            title TEXT NOT NULL,
            done INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL,
            FOREIGN KEY(owner_id) REFERENCES users(id) ON DELETE CASCADE
        )
        """
    )

    app = App(max_body_bytes=2 * 1024 * 1024, request_timeout=15.0)
    app.use(security_headers())
    app.use(cors(origins=["http://localhost:3000"]))
    app.use(rate_limit(max_requests=200, window="1m"))
    app.use(compress(min_size="1KB", brotli=True, gzip=True))
    app.use(json_parser(limit="1MB"))
    app.use(logger(format="dev", skip_paths=["/health", "/metrics"]))

    app.enable_metrics("/metrics")
    app.enable_openapi("/openapi.json", title="Sadeh Items API", version="1.0.0")

    def on_error(err, req, res):
        if isinstance(err, ValidationError):
            return res.status(400).json(err.to_dict())
        res.status(500).json({"error": "Internal Server Error"})

    app.on_error(on_error)
    app.on_shutdown(db.close)

    def health(req, res):
        res.json({"status": "ok"})

    def register(req, res):
        data = register_schema.validate(req.body)
        if db.fetch_one("SELECT id FROM users WHERE email = ?", (data["email"],)):
            return res.status(409).json({"error": "Email already registered"})
        pw_hash = hash_password(data["password"])
        with db.transaction() as cur:
            cur.execute(
                "INSERT INTO users (email, name, role, password_hash, created_at) VALUES (?, ?, ?, ?, ?)",
                (data["email"], data["name"], "user", pw_hash, int(time.time())),
            )
            user_id = cur.lastrowid
        tokens = jwt.create_pair({"sub": user_id, "email": data["email"], "role": "user"})
        res.status(201).json({"user": {"id": user_id, "email": data["email"], "name": data["name"]}, **tokens})

    def login(req, res):
        data = login_schema.validate(req.body)
        user = db.fetch_one("SELECT * FROM users WHERE email = ?", (data["email"],))
        if not user or not verify_password(data["password"], user["password_hash"]):
            return res.status(401).json({"error": "Invalid credentials"})
        tokens = jwt.create_pair({"sub": user["id"], "email": user["email"], "role": user["role"]})
        res.json(tokens)

    def list_items(req, res):
        rows = db.fetch_all(
            "SELECT id, title, done, created_at FROM items WHERE owner_id = ? ORDER BY id DESC",
            (req.user["sub"],),
        )
        res.json({"items": [{**r, "done": bool(r["done"])} for r in rows]})

    def create_item(req, res):
        data = create_item_schema.validate(req.body)
        now = int(time.time())
        with db.transaction() as cur:
            cur.execute(
                "INSERT INTO items (owner_id, title, done, created_at) VALUES (?, ?, ?, ?)",
                (req.user["sub"], data["title"], int(data["done"]), now),
            )
            item_id = cur.lastrowid
        res.status(201).json({"id": item_id, "title": data["title"], "done": data["done"], "created_at": now})

    def delete_item(req, res):
        changed = db.execute(
            "DELETE FROM items WHERE id = ? AND owner_id = ?",
            (int(req.params["id"]), req.user["sub"]),
        )
        if not changed:
            return res.status(404).json({"error": "Item not found"})
        res.empty(204)

    def admin_stats(req, res):
        users_cnt = db.fetch_one("SELECT COUNT(*) AS cnt FROM users")["cnt"]
        items_cnt = db.fetch_one("SELECT COUNT(*) AS cnt FROM items")["cnt"]
        res.json({"users": users_cnt, "items": items_cnt})

    auth_router = Router()
    auth_router.post("/register", register, summary="Register user", request_schema=register_schema)
    auth_router.post("/login", login, summary="Login user", request_schema=login_schema)

    items_router = Router()
    items_router.use(require_auth())
    items_router.get("/", list_items, summary="List authenticated user's items")
    items_router.post("/", create_item, summary="Create item", request_schema=create_item_schema)
    items_router.delete("/:id", delete_item, summary="Delete item")

    app.get("/health", health, summary="Health check")
    app.use("/api/auth", auth_router)
    app.use("/api/items", items_router)
    app.get("/api/admin/stats", require_auth(), require_role("admin"), admin_stats, summary="Admin stats")
    return app, db


if __name__ == "__main__":
    api, _db = create_app()
    api.listen(port=int(os.environ.get("PORT", "3000")), host="127.0.0.1")
