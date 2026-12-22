"""Streaming multipart file uploads powered by Rust (`multer`) + temp-file spooling.

Example:
    from sadeh import App
    from sadeh.uploads import upload

    app = App()

    async def upload_image(req, res):
        image = req.file
        await image.save("uploads/")
        res.json({"filename": image.filename, "size": image.size, "url": image.url})

    app.post("/upload", upload("image"), upload_image)
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Iterable, Protocol

from sadeh.middleware import parse_size


class StorageAdapter(Protocol):
    """Protocol for optional upload storage backends (Local, S3, Cloudinary, etc.)."""

    async def save(self, uploaded_file: Any, *, key: str | None = None) -> str:
        ...

    async def delete(self, identifier: str) -> bool:
        ...


class LocalStorage:
    """Built-in local filesystem storage adapter (delegates to Rust-backed `UploadedFile`)."""

    def __init__(self, directory: str | Path = "uploads/") -> None:
        self.directory = str(directory)

    async def save(self, uploaded_file: Any, *, key: str | None = None) -> str:
        return await uploaded_file.save(self.directory, filename=key)

    async def delete(self, identifier: str) -> bool:
        target = Path(identifier)
        if target.exists():
            import asyncio

            await asyncio.to_thread(target.unlink)
            return True
        return False


@dataclass(frozen=True, slots=True)
class UploadSpec:
    """Route-level streaming upload configuration compiled into `sadeh-core`."""

    options: dict[str, Any]
    filename_callback: Callable[[str], str] | None = None


def _build_spec(
    *,
    fields: list[dict[str, Any]],
    max_size: int | str,
    max_total_size: int | str | None,
    max_files: int,
    allowed_types: Iterable[str] | None,
    allowed_extensions: Iterable[str] | None,
    destination: str | Path | None,
    temp_dir: str | Path | None,
    filename: str | Callable[[str], str],
    url_prefix: str | None,
    required: bool,
) -> UploadSpec:
    if isinstance(max_files, bool) or not isinstance(max_files, int) or max_files <= 0:
        raise ValueError(f"max_files must be a positive int (got {max_files!r})")

    max_file_bytes = parse_size(max_size, "max_size")
    total_bytes = (
        parse_size(max_total_size, "max_total_size")
        if max_total_size is not None
        else max_file_bytes * max_files
    )

    filename_callback: Callable[[str], str] | None = None
    if callable(filename):
        strategy = "secure"
        filename_callback = filename
    elif filename in {"secure", "original"}:
        strategy = filename
    else:
        raise ValueError(
            "filename must be 'secure', 'original', or a callable(original_filename) -> str"
        )

    opts: dict[str, Any] = {
        "fields": fields,
        "max_file_size": max_file_bytes,
        "max_total_size": total_bytes,
        "max_files": max_files,
        "allowed_types": list(allowed_types) if allowed_types is not None else None,
        "allowed_extensions": (
            list(allowed_extensions) if allowed_extensions is not None else None
        ),
        "destination": str(destination) if destination is not None else None,
        "temp_dir": str(temp_dir) if temp_dir is not None else None,
        "filename_strategy": strategy,
        "url_prefix": url_prefix,
        "required": bool(required),
    }
    return UploadSpec(options=opts, filename_callback=filename_callback)


class _UploadFactory:
    """Callable namespace providing `upload(...)`, `upload.multiple(...)`, `upload.fields(...)`."""

    def __call__(
        self,
        field_name: str,
        *,
        max_size: int | str = "10MB",
        allowed_types: Iterable[str] | None = None,
        allowed_extensions: Iterable[str] | None = None,
        destination: str | Path | None = None,
        temp_dir: str | Path | None = None,
        filename: str | Callable[[str], str] = "secure",
        url_prefix: str | None = None,
        required: bool = False,
    ) -> UploadSpec:
        """Accept a single uploaded file for `field_name` (accessible as `req.file`)."""
        if not isinstance(field_name, str) or not field_name:
            raise ValueError("field_name must be a non-empty string")
        return _build_spec(
            fields=[{"name": field_name, "max_count": 1}],
            max_size=max_size,
            max_total_size=max_size,
            max_files=1,
            allowed_types=allowed_types,
            allowed_extensions=allowed_extensions,
            destination=destination,
            temp_dir=temp_dir,
            filename=filename,
            url_prefix=url_prefix,
            required=required,
        )

    def multiple(
        self,
        field_name: str,
        *,
        max_files: int = 10,
        max_size: int | str = "10MB",
        max_total_size: int | str | None = None,
        allowed_types: Iterable[str] | None = None,
        allowed_extensions: Iterable[str] | None = None,
        destination: str | Path | None = None,
        temp_dir: str | Path | None = None,
        filename: str | Callable[[str], str] = "secure",
        url_prefix: str | None = None,
        required: bool = False,
    ) -> UploadSpec:
        """Accept multiple uploaded files for `field_name` (`req.files[field_name]`)."""
        if not isinstance(field_name, str) or not field_name:
            raise ValueError("field_name must be a non-empty string")
        return _build_spec(
            fields=[{"name": field_name, "max_count": max_files}],
            max_size=max_size,
            max_total_size=max_total_size,
            max_files=max_files,
            allowed_types=allowed_types,
            allowed_extensions=allowed_extensions,
            destination=destination,
            temp_dir=temp_dir,
            filename=filename,
            url_prefix=url_prefix,
            required=required,
        )

    def fields(
        self,
        rules: Iterable[dict[str, Any]],
        *,
        max_size: int | str = "10MB",
        max_total_size: int | str | None = None,
        allowed_types: Iterable[str] | None = None,
        allowed_extensions: Iterable[str] | None = None,
        destination: str | Path | None = None,
        temp_dir: str | Path | None = None,
        filename: str | Callable[[str], str] = "secure",
        url_prefix: str | None = None,
        required: bool = False,
    ) -> UploadSpec:
        """Accept multiple named file fields (`[{'name': 'avatar', 'max_count': 1}, ...]`)."""
        normalized: list[dict[str, Any]] = []
        total_max = 0
        for item in rules:
            if not isinstance(item, dict) or not item.get("name"):
                raise ValueError("each field rule must be a dict containing a non-empty 'name'")
            max_count = item.get("max_count", 1)
            if isinstance(max_count, bool) or not isinstance(max_count, int) or max_count <= 0:
                raise ValueError(f"max_count for '{item['name']}' must be a positive int")
            normalized.append({"name": str(item["name"]), "max_count": max_count})
            total_max += max_count
        if not normalized:
            raise ValueError("upload.fields() requires at least one field rule")
        return _build_spec(
            fields=normalized,
            max_size=max_size,
            max_total_size=max_total_size,
            max_files=total_max,
            allowed_types=allowed_types,
            allowed_extensions=allowed_extensions,
            destination=destination,
            temp_dir=temp_dir,
            filename=filename,
            url_prefix=url_prefix,
            required=required,
        )


upload = _UploadFactory()

__all__ = [
    "upload",
    "UploadSpec",
    "StorageAdapter",
    "LocalStorage",
]
