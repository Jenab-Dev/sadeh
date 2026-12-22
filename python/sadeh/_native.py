"""Single import seam for the compiled Rust extension module (`sadeh._core`)."""

from __future__ import annotations

from types import ModuleType

from sadeh.errors import NativeExtensionNotBuiltError

_MISSING_MESSAGE = (
    "Sadeh's Rust native core (`sadeh._core`) is not built for this Python environment.\n"
    "End users will receive prebuilt wheels via `pip install sadeh`.\n"
    "When developing from source, install Rust 1.85+ and run:\n"
    "    pip install \"maturin>=1.9.4\"\n"
    "    maturin develop --release\n"
    "See docs/phase-1-setup.md for platform setup instructions (including Windows custom disk paths)."
)


def load_native() -> ModuleType:
    """Import and return `sadeh._core`, or raise an actionable error."""
    try:
        from sadeh import _core  # type: ignore[attr-defined]
    except ImportError as exc:
        raise NativeExtensionNotBuiltError(_MISSING_MESSAGE) from exc
    return _core
