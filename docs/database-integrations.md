# Database Integrations

Sadeh does not force an ORM or couple its core runtime to any database driver.

## Built-In SQLite Helper (Zero Extra Dependencies)

```python
from sadeh import App
from sadeh.db import SQLiteDatabase

db = SQLiteDatabase("app.db")
db.execute("CREATE TABLE IF NOT EXISTS users (id INTEGER PRIMARY KEY, name TEXT NOT NULL)")

app = App()
app.on_shutdown(db.close)

def list_users(req, res):
    res.json(db.fetch_all("SELECT id, name FROM users"))

def create_user(req, res):
    # Always pass parameters separately — never format user input into SQL strings.
    db.execute("INSERT INTO users (name) VALUES (?)", (req.body["name"],))
    res.status(201).json({"created": True})

app.get("/users", list_users)
app.post("/users", create_user)
```

## Optional External Databases

Install only the driver your project uses and manage connections via `app.on_startup` / `app.on_shutdown`:

- **PostgreSQL (`psycopg` or `asyncpg`):** initialize a connection pool on startup, close on shutdown, use `%s` / `$1` parameterized queries.
- **MySQL (`pymysql` or `aiomysql`):** initialize pool on startup, pass parameters as tuples.
- **MongoDB (`pymongo`):** create one `MongoClient` per process, close on shutdown.
- **Redis (`redis`):** implement `sadeh.cache.CacheBackend` or `sadeh.auth.SessionStore` to share cache/sessions across multiple workers and restarts.
