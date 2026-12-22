"""Reproducible 6-framework head-to-head benchmark runner for Sadeh.

Compares Sadeh against FastAPI+Uvicorn, Starlette+Uvicorn, Flask 3.1.3 (Werkzeug dev server),
Express.js, and Fastify on identical workloads using an external Node.js keep-alive client
(`benchmarks/loadgen.mjs`). Never fabricates results.
"""

from __future__ import annotations

import concurrent.futures
import json
import os
import pathlib
import platform
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parents[1]
LOADGEN = ROOT / "benchmarks" / "loadgen.mjs"
VENV_PY = ROOT / ".venv" / "Scripts" / "python.exe"
BENCH_PY = pathlib.Path(r"I:\dev\bench-venv\Scripts\python.exe")
BENCH_NODE_DIR = pathlib.Path(r"I:\dev\bench-node")


def _wait_for_port(log_file: pathlib.Path, timeout: float = 15.0) -> int:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if log_file.exists():
            txt = log_file.read_text(encoding="utf-8", errors="ignore").strip()
            for line in txt.splitlines():
                if line.startswith("PORT="):
                    return int(line.split("=", 1)[1].strip())
        time.sleep(0.1)
    raise RuntimeError(f"Server did not report PORT in {timeout}s")


def _rss_mb(pid: int) -> float | None:
    try:
        ps = (
            f"$children = Get-CimInstance Win32_Process -Filter 'ParentProcessId={pid}'; "
            f"$target = if ($children) {{ ($children | Select-Object -First 1).ProcessId }} else {{ {pid} }}; "
            "(Get-Process -Id $target).WorkingSet64"
        )
        out = subprocess.check_output(
            ["powershell", "-NoProfile", "-Command", ps],
            text=True,
        ).strip()
        return round(int(out) / (1024 * 1024), 2)
    except Exception:
        return None


def _run_loadgen(
    port: int,
    path: str,
    concurrency: int,
    total: int,
    enc: str = "",
    clients: int = 4,
) -> dict:
    """Fan out across `clients` independent Node.js processes so the load generator
    never saturates a single client core before the server hits its real ceiling.
    """
    c_each = max(1, concurrency // clients)
    n_each = max(1, total // clients)
    effective_total = n_each * clients

    def _one(_: int) -> dict:
        args = ["node", str(LOADGEN), str(port), path, str(c_each), str(n_each)]
        if enc:
            args.append(enc)
        out = subprocess.check_output(args, text=True).strip()
        return json.loads(out)

    t0 = time.perf_counter()
    with concurrent.futures.ThreadPoolExecutor(max_workers=clients) as pool:
        parts = list(pool.map(_one, range(clients)))
    wall_s = time.perf_counter() - t0

    return {
        "path": path,
        "encoding": enc or "identity",
        "concurrency": c_each * clients,
        "clients": clients,
        "requests": effective_total,
        "errors": sum(p["errors"] for p in parts),
        "avg_bytes": round(sum(p["avg_bytes"] for p in parts) / len(parts), 1),
        "elapsed_s": round(wall_s, 3),
        "rps": round(effective_total / wall_s, 1),
        "sum_client_rps": round(sum(p["rps"] for p in parts), 1),
        "p50_ms": round(sum(p["p50_ms"] for p in parts) / len(parts), 3),
        "p95_ms": round(sum(p["p95_ms"] for p in parts) / len(parts), 3),
        "p99_ms": round(sum(p["p99_ms"] for p in parts) / len(parts), 3),
    }


def _bench_cmd(
    label: str,
    cmd: list[str],
    script_name: str,
    server_code: str,
    cases: list[tuple[str, int, int, str]],
    cwd: pathlib.Path | None = None,
) -> dict:
    tmp_dir = pathlib.Path(tempfile.mkdtemp(prefix="sadeh_bench_"))
    script = tmp_dir / script_name
    port_file = tmp_dir / "port.txt"
    script.write_text(server_code, encoding="utf-8")

    with port_file.open("w", encoding="utf-8") as log_fh:
        proc = subprocess.Popen(
            [*cmd, str(script)],
            stdout=log_fh,
            stderr=subprocess.DEVNULL,
            cwd=str(cwd) if cwd else None,
        )
    try:
        port = _wait_for_port(port_file)
        results = []
        for path, concurrency, total, enc in cases:
            res = _run_loadgen(port, path, concurrency, total, enc=enc)
            results.append(res)
        return {
            "framework": label,
            "status": "measured",
            "rss_mb": _rss_mb(proc.pid),
            "results": results,
        }
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
        shutil.rmtree(tmp_dir, ignore_errors=True)


def _has_python_module(python_exe: pathlib.Path, module: str) -> bool:
    if not python_exe.exists():
        return False
    res = subprocess.run(
        [
            str(python_exe),
            "-c",
            f"import importlib.util, sys; sys.exit(0 if importlib.util.find_spec('{module}') else 1)",
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    return res.returncode == 0


def _node_version() -> str:
    return subprocess.check_output(["node", "--version"], text=True).strip()


def _py_pkg_ver(python_exe: pathlib.Path, pkg: str) -> str:
    try:
        return subprocess.check_output(
            [str(python_exe), "-c", f"import importlib.metadata as m; print(m.version('{pkg}'))"],
            text=True,
        ).strip()
    except Exception:
        return "unknown"


def _node_pkg_ver(pkg: str) -> str:
    p = BENCH_NODE_DIR / "node_modules" / pkg / "package.json"
    if p.exists():
        return json.loads(p.read_text(encoding="utf-8")).get("version", "unknown")
    return "unknown"


def main() -> None:
    if not shutil.which("node"):
        raise SystemExit("node.exe is required for benchmarks/loadgen.mjs")

    std_cases = [
        ("/json", 64, 20000, ""),
        ("/users/42", 64, 20000, ""),
        ("/large", 64, 10000, ""),
    ]

    sadeh_code = """
import time
from sadeh import App
from sadeh.middleware import compress

app = App()
app.use(compress(min_size=256, gzip=True, brotli=True, brotli_quality=4))

def hello(req, res):
    res.json({"message": "Hello, World!"})

async def ahello(req, res):
    res.json({"message": "Hello, World!"})

def user(req, res):
    res.json({"id": req.params["id"]})

LARGE_PAYLOAD = {"items": ["sadeh-benchmark-payload-string"] * 60}
def large(req, res):
    res.json(LARGE_PAYLOAD)

app.get("/json", hello)
app.get("/async-json", ahello)
app.get("/users/:id", user)
app.get("/large", large)

h = app.start(port=0, host="127.0.0.1")
print(f"PORT={h.port}", flush=True)
while True:
    time.sleep(1)
"""

    fastapi_code = """
import socket
import uvicorn
from fastapi import FastAPI
from starlette.middleware.gzip import GZipMiddleware

app = FastAPI()
app.add_middleware(GZipMiddleware, minimum_size=256)
LARGE_PAYLOAD = {"items": ["sadeh-benchmark-payload-string"] * 60}

@app.get("/json")
async def hello():
    return {"message": "Hello, World!"}

@app.get("/users/{uid}")
async def user(uid: str):
    return {"id": uid}

@app.get("/large")
async def large():
    return LARGE_PAYLOAD

sock = socket.socket()
sock.bind(("127.0.0.1", 0))
port = sock.getsockname()[1]
sock.close()
print(f"PORT={port}", flush=True)
uvicorn.run(app, host="127.0.0.1", port=port, log_level="error", access_log=False)
"""

    starlette_code = """
import socket
import uvicorn
from starlette.applications import Starlette
from starlette.middleware import Middleware
from starlette.middleware.gzip import GZipMiddleware
from starlette.responses import JSONResponse
from starlette.routing import Route

LARGE_PAYLOAD = {"items": ["sadeh-benchmark-payload-string"] * 60}

async def hello(request):
    return JSONResponse({"message": "Hello, World!"})

async def user(request):
    return JSONResponse({"id": request.path_params["uid"]})

async def large(request):
    return JSONResponse(LARGE_PAYLOAD)

app = Starlette(
    routes=[
        Route("/json", hello),
        Route("/users/{uid}", user),
        Route("/large", large),
    ],
    middleware=[Middleware(GZipMiddleware, minimum_size=256)],
)

sock = socket.socket()
sock.bind(("127.0.0.1", 0))
port = sock.getsockname()[1]
sock.close()
print(f"PORT={port}", flush=True)
uvicorn.run(app, host="127.0.0.1", port=port, log_level="error", access_log=False)
"""

    flask_code = """
import socket
from flask import Flask, jsonify

app = Flask(__name__)
LARGE_PAYLOAD = {"items": ["sadeh-benchmark-payload-string"] * 60}

@app.get("/json")
def hello():
    return jsonify({"message": "Hello, World!"})

@app.get("/users/<uid>")
def user(uid):
    return jsonify({"id": uid})

@app.get("/large")
def large():
    return jsonify(LARGE_PAYLOAD)

sock = socket.socket()
sock.bind(("127.0.0.1", 0))
port = sock.getsockname()[1]
sock.close()
print(f"PORT={port}", flush=True)
app.run(host="127.0.0.1", port=port, threaded=True, use_reloader=False)
"""

    express_code = f"""
const express = require({json.dumps(str(BENCH_NODE_DIR / 'node_modules' / 'express'))});
const app = express();
const LARGE_PAYLOAD = {{ items: Array(60).fill("sadeh-benchmark-payload-string") }};
app.get("/json", (req, res) => res.json({{ message: "Hello, World!" }}));
app.get("/users/:id", (req, res) => res.json({{ id: req.params.id }}));
app.get("/large", (req, res) => res.json(LARGE_PAYLOAD));
const srv = app.listen(0, "127.0.0.1", () => {{
  console.log("PORT=" + srv.address().port);
}});
"""

    fastify_code = f"""
const Fastify = require({json.dumps(str(BENCH_NODE_DIR / 'node_modules' / 'fastify'))});
const app = Fastify({{ logger: false }});
const LARGE_PAYLOAD = {{ items: Array(60).fill("sadeh-benchmark-payload-string") }};
app.get("/json", async () => ({{ message: "Hello, World!" }}));
app.get("/users/:id", async (req) => ({{ id: req.params.id }}));
app.get("/large", async () => LARGE_PAYLOAD);
app.listen({{ port: 0, host: "127.0.0.1" }}).then((addr) => {{
  const u = new URL(addr);
  console.log("PORT=" + u.port);
}});
"""

    report: dict = {
        "hardware": {
            "platform": platform.platform(),
            "machine": platform.machine(),
            "cpu_count": os.cpu_count(),
            "python": sys.version.split()[0],
            "node": _node_version(),
        },
        "client": "benchmarks/loadgen.mjs (4 external Node.js processes, 16 keep-alive sockets each = 64 total, 300 warmup/client)",
        "frameworks": [],
    }

    sadeh_py = VENV_PY if VENV_PY.exists() else pathlib.Path(sys.executable)
    report["frameworks"].append(
        _bench_cmd(
            "Sadeh 0.1.0 (release, Rust Hyper + single process, compress br/gzip enabled)",
            [str(sadeh_py), "-u"],
            "server.py",
            sadeh_code,
            [
                ("/json", 64, 20000, ""),
                ("/async-json", 64, 20000, ""),
                ("/users/42", 64, 20000, ""),
                ("/large", 64, 10000, ""),
                ("/large", 64, 10000, "gzip"),
                ("/large", 64, 10000, "br"),
            ],
        )
    )

    if _has_python_module(BENCH_PY, "fastapi") and _has_python_module(BENCH_PY, "uvicorn"):
        fa_ver = _py_pkg_ver(BENCH_PY, "fastapi")
        uv_ver = _py_pkg_ver(BENCH_PY, "uvicorn")
        report["frameworks"].append(
            _bench_cmd(
                f"FastAPI {fa_ver} + Uvicorn {uv_ver} (single worker, GZipMiddleware)",
                [str(BENCH_PY), "-u"],
                "server.py",
                fastapi_code,
                [*std_cases, ("/large", 64, 10000, "gzip")],
            )
        )
    else:
        report["frameworks"].append({"framework": "FastAPI", "status": "not installed"})

    if _has_python_module(BENCH_PY, "starlette") and _has_python_module(BENCH_PY, "uvicorn"):
        st_ver = _py_pkg_ver(BENCH_PY, "starlette")
        uv_ver = _py_pkg_ver(BENCH_PY, "uvicorn")
        report["frameworks"].append(
            _bench_cmd(
                f"Starlette {st_ver} + Uvicorn {uv_ver} (single worker, GZipMiddleware)",
                [str(BENCH_PY), "-u"],
                "server.py",
                starlette_code,
                [*std_cases, ("/large", 64, 10000, "gzip")],
            )
        )
    else:
        report["frameworks"].append({"framework": "Starlette", "status": "not installed"})

    if _has_python_module(BENCH_PY, "flask"):
        fl_ver = _py_pkg_ver(BENCH_PY, "flask")
        report["frameworks"].append(
            _bench_cmd(
                f"Flask {fl_ver} (Werkzeug threaded dev server — NOT production WSGI)",
                [str(BENCH_PY), "-u"],
                "server.py",
                flask_code,
                [
                    ("/json", 64, 4000, ""),
                    ("/users/42", 64, 4000, ""),
                    ("/large", 64, 2000, ""),
                ],
            )
        )
    else:
        report["frameworks"].append({"framework": "Flask", "status": "not installed"})

    if (BENCH_NODE_DIR / "node_modules" / "express").exists():
        ex_ver = _node_pkg_ver("express")
        report["frameworks"].append(
            _bench_cmd(
                f"Express.js {ex_ver} (Node.js {_node_version()}, single process, no compression mw)",
                ["node"],
                "server.js",
                express_code,
                std_cases,
                cwd=BENCH_NODE_DIR,
            )
        )
    else:
        report["frameworks"].append({"framework": "Express.js", "status": "not installed"})

    if (BENCH_NODE_DIR / "node_modules" / "fastify").exists():
        fy_ver = _node_pkg_ver("fastify")
        report["frameworks"].append(
            _bench_cmd(
                f"Fastify {fy_ver} (Node.js {_node_version()}, single process, no compression mw)",
                ["node"],
                "server.js",
                fastify_code,
                std_cases,
                cwd=BENCH_NODE_DIR,
            )
        )
    else:
        report["frameworks"].append({"framework": "Fastify", "status": "not installed"})

    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
