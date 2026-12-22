# Phase 1 Build & Setup Guide

Sadeh requires **Rust >= 1.85**, a C linker (MinGW-w64 UCRT GNU or MSVC on Windows), and **Python >= 3.10** with `maturin >= 1.9.4` to build from source. End users installing prebuilt wheels (`pip install sadeh`) will not need Rust.

## Verified Windows GNU Setup (`I:\dev`, Keeps `C:` Clean)

This environment was verified with **Rust 1.100.1 (`x86_64-pc-windows-gnu`)**, **WinLibs MinGW-w64 GCC 16.2.0 UCRT (`dlltool 2.47`)**, **Python 3.14.3**, and **`maturin 1.16.0`**.

```powershell
# Redirect Rust, Cargo, pip cache, and temp files away from C:
$env:RUSTUP_HOME = "I:\dev\rustup"
$env:CARGO_HOME  = "I:\dev\cargo"
$env:TMP         = "I:\dev\tmp"
$env:TEMP        = "I:\dev\tmp"
$env:PIP_CACHE_DIR = "I:\dev\pip-cache"
$env:Path        = "I:\dev\cargo\bin;I:\dev\mingw64\bin;$env:Path"
```

When unpacking portable WinLibs `.zip` archives on Windows, prefer `tar.exe -xf winlibs.zip -C I:\dev` instead of `Expand-Archive` (seconds vs minutes).

### Build & Test Commands

```powershell
# 1. Create & activate virtual environment
python -m venv .venv
.\.venv\Scripts\Activate.ps1

# 2. Install build & test dependencies
pip install "maturin>=1.9.4,<2.0" pytest

# 3. Run pure Rust core tests (no Python required)
cargo test -p sadeh-core

# 4. Build and install sadeh._core into .venv
maturin develop --release

# 5. Run Python API + live HTTP integration tests
python -m unittest discover -s tests/python -v

# 6. Run the Phase 1 baseline benchmark
python benchmarks/phase1_baseline.py

# 7. Run the example server
python examples/hello.py
```

## Notes on PyO3 0.30 & Distribution

- `crates/sadeh-py/Cargo.toml` omits the deprecated `extension-module` feature (`maturin >= 1.9.4` handles wheel extension configuration automatically while keeping `cargo test` working).
- For final PyPI Windows wheel distribution (Phase 6), MSVC (`x86_64-pc-windows-msvc`) builds remain preferred alongside Linux (`manylinux`) and macOS wheels in CI.
