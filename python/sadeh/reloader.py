"""Zero-dependency development auto-reloader for `app.listen(..., reload=True)`."""

from __future__ import annotations

import os
import subprocess
import sys
import time
from pathlib import Path

RELOAD_ENV_FLAG = "SADEH_RELOAD_CHILD"
_IGNORE_DIRS = frozenset(
    {".git", ".venv", "venv", "__pycache__", "node_modules", "target", "dist", "build"}
)


def is_reload_child() -> bool:
    return os.environ.get(RELOAD_ENV_FLAG) == "1"


def _snapshot_mtimes(root: Path) -> dict[str, float]:
    mtimes: dict[str, float] = {}
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = [d for d in dirnames if d not in _IGNORE_DIRS and not d.startswith(".")]
        for fname in filenames:
            if not fname.endswith(".py"):
                continue
            full = os.path.join(dirpath, fname)
            try:
                mtimes[full] = os.stat(full).st_mtime
            except OSError:
                continue
    return mtimes


def run_with_reloader(*, watch_dir: str | Path | None = None, interval: float = 0.5) -> None:
    """Supervise the current Python script and restart it whenever a `.py` file changes."""
    root = Path(watch_dir) if watch_dir is not None else Path.cwd()
    env = dict(os.environ)
    env[RELOAD_ENV_FLAG] = "1"
    cmd = [sys.executable, *sys.argv]

    print(f"[sadeh] Auto-reload enabled (watching {root})")
    last = _snapshot_mtimes(root)
    proc = subprocess.Popen(cmd, env=env)
    try:
        while True:
            time.sleep(interval)
            if proc.poll() is not None:
                # Child exited on its own (e.g., syntax/startup error); wait for next save to retry.
                current = _snapshot_mtimes(root)
                changed = _find_change(last, current)
                if changed is not None:
                    last = current
                    print(f"[sadeh] Detected change in {changed}, restarting...")
                    proc = subprocess.Popen(cmd, env=env)
                continue

            current = _snapshot_mtimes(root)
            changed = _find_change(last, current)
            if changed is not None:
                last = current
                print(f"[sadeh] Detected change in {changed}, reloading...")
                _stop_child(proc)
                proc = subprocess.Popen(cmd, env=env)
    except KeyboardInterrupt:
        _stop_child(proc)


def _find_change(old: dict[str, float], new: dict[str, float]) -> str | None:
    for path, mtime in new.items():
        if old.get(path) != mtime:
            return Path(path).name
    for path in old:
        if path not in new:
            return Path(path).name
    return None


def _stop_child(proc: subprocess.Popen[bytes]) -> None:
    if proc.poll() is not None:
        return
    proc.terminate()
    try:
        proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=2)


__all__ = ["RELOAD_ENV_FLAG", "is_reload_child", "run_with_reloader"]
