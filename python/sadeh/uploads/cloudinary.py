"""Optional Cloudinary upload storage adapter.

Requires the optional `cloudinary` package (`pip install sadeh[cloudinary]`), or pass
a preconfigured `uploader` object for custom auth/testing.
"""

from __future__ import annotations

import asyncio
from pathlib import Path
from typing import Any


class CloudinaryStorage:
    """Upload adapter sending `UploadedFile.path` directly to Cloudinary."""

    def __init__(
        self,
        *,
        folder: str | None = None,
        cloud_name: str | None = None,
        api_key: str | None = None,
        api_secret: str | None = None,
        resource_type: str = "auto",
        uploader: Any = None,
    ) -> None:
        self.folder = folder.strip("/") if folder else None
        self.cloud_name = cloud_name
        self.api_key = api_key
        self.api_secret = api_secret
        self.resource_type = resource_type
        self._uploader = uploader
        self._configured = False

    def _get_uploader(self) -> Any:
        if self._uploader is not None:
            return self._uploader
        try:
            import cloudinary  # type: ignore[import-not-found]
            import cloudinary.uploader  # type: ignore[import-not-found]
        except ImportError as exc:
            raise ImportError(
                "CloudinaryStorage requires optional dependency 'cloudinary'. "
                "Install it with: pip install sadeh[cloudinary]"
            ) from exc
        if not self._configured and any((self.cloud_name, self.api_key, self.api_secret)):
            cfg: dict[str, Any] = {"secure": True}
            if self.cloud_name:
                cfg["cloud_name"] = self.cloud_name
            if self.api_key:
                cfg["api_key"] = self.api_key
            if self.api_secret:
                cfg["api_secret"] = self.api_secret
            cloudinary.config(**cfg)
            self._configured = True
        self._uploader = cloudinary.uploader
        return self._uploader

    async def save(
        self,
        uploaded_file: Any,
        *,
        key: str | None = None,
        resource_type: str | None = None,
        **options: Any,
    ) -> str:
        uploader = self._get_uploader()
        public_id = key
        if public_id is None and getattr(uploaded_file, "filename", None):
            public_id = Path(uploaded_file.filename).stem
        params: dict[str, Any] = {
            "resource_type": resource_type or self.resource_type,
        }
        if self.folder:
            params["folder"] = self.folder
        if public_id:
            params["public_id"] = public_id
        params.update(options)

        source_path = str(uploaded_file.path)
        result = await asyncio.to_thread(uploader.upload, source_path, **params)
        url = result.get("secure_url") or result.get("url")
        if not url:
            raise RuntimeError("Cloudinary upload response did not include a URL")
        return str(url)

    async def delete(
        self,
        identifier: str,
        *,
        resource_type: str = "image",
    ) -> bool:
        uploader = self._get_uploader()
        result = await asyncio.to_thread(
            uploader.destroy,
            identifier,
            resource_type=resource_type,
        )
        return result.get("result") in {"ok", "deleted"}


__all__ = ["CloudinaryStorage"]
