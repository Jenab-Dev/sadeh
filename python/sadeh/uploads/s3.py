"""Optional Amazon S3 and S3-compatible (MinIO, Cloudflare R2, Spaces) upload storage adapter.

Requires the optional `boto3` package (`pip install sadeh[s3]`), or pass an already
constructed `client` object for custom auth/testing.
"""

from __future__ import annotations

import asyncio
import posixpath
from typing import Any


def _sanitize_object_key(prefix: str, key: str) -> str:
    if "\x00" in key or "\\" in key:
        raise ValueError(f"invalid S3 object key: {key!r}")
    parts = [p for p in key.strip().lstrip("/").split("/") if p]
    if not parts or any(p in {".", ".."} for p in parts):
        raise ValueError(f"unsafe S3 object key: {key!r}")
    clean_prefix = prefix.strip().strip("/")
    joined = f"{clean_prefix}/{'/'.join(parts)}" if clean_prefix else "/".join(parts)
    return posixpath.normpath(joined)


class S3Storage:
    """Streaming upload adapter writing `UploadedFile.path` directly to S3 via `boto3`."""

    def __init__(
        self,
        bucket: str,
        *,
        prefix: str = "",
        region_name: str | None = None,
        endpoint_url: str | None = None,
        acl: str | None = None,
        public_base_url: str | None = None,
        client: Any = None,
    ) -> None:
        if not bucket or not isinstance(bucket, str):
            raise ValueError("bucket must be a non-empty string")
        self.bucket = bucket
        self.prefix = prefix
        self.region_name = region_name
        self.endpoint_url = endpoint_url.rstrip("/") if endpoint_url else None
        self.acl = acl
        self.public_base_url = public_base_url.rstrip("/") if public_base_url else None
        self._client = client

    def _get_client(self) -> Any:
        if self._client is not None:
            return self._client
        try:
            import boto3  # type: ignore[import-not-found]
        except ImportError as exc:
            raise ImportError(
                "S3Storage requires optional dependency 'boto3'. "
                "Install it with: pip install sadeh[s3]"
            ) from exc
        kwargs: dict[str, Any] = {}
        if self.region_name:
            kwargs["region_name"] = self.region_name
        if self.endpoint_url:
            kwargs["endpoint_url"] = self.endpoint_url
        self._client = boto3.client("s3", **kwargs)
        return self._client

    def url_for(self, key: str) -> str:
        clean_key = key.lstrip("/")
        if self.public_base_url:
            return f"{self.public_base_url}/{clean_key}"
        if self.endpoint_url:
            return f"{self.endpoint_url}/{self.bucket}/{clean_key}"
        if self.region_name:
            return f"https://{self.bucket}.s3.{self.region_name}.amazonaws.com/{clean_key}"
        return f"https://{self.bucket}.s3.amazonaws.com/{clean_key}"

    async def save(
        self,
        uploaded_file: Any,
        *,
        key: str | None = None,
        extra_args: dict[str, Any] | None = None,
    ) -> str:
        """Stream `uploaded_file.path` directly to S3 without buffering the file in Python RAM."""
        object_key = _sanitize_object_key(self.prefix, key or uploaded_file.filename)
        args: dict[str, Any] = {}
        if getattr(uploaded_file, "content_type", None):
            args["ContentType"] = uploaded_file.content_type
        if self.acl:
            args["ACL"] = self.acl
        if extra_args:
            args.update(extra_args)

        client = self._get_client()
        source_path = str(uploaded_file.path)

        def _upload() -> None:
            if args:
                client.upload_file(source_path, self.bucket, object_key, ExtraArgs=args)
            else:
                client.upload_file(source_path, self.bucket, object_key)

        await asyncio.to_thread(_upload)
        return self.url_for(object_key)

    async def delete(self, identifier: str) -> bool:
        """Delete an object by key (also accepts full `url_for()` URLs inside this bucket)."""
        key = identifier
        if self.public_base_url and key.startswith(self.public_base_url + "/"):
            key = key[len(self.public_base_url) + 1 :]
        elif self.endpoint_url and key.startswith(f"{self.endpoint_url}/{self.bucket}/"):
            key = key[len(f"{self.endpoint_url}/{self.bucket}/") :]
        clean_key = _sanitize_object_key("", key)
        client = self._get_client()
        await asyncio.to_thread(client.delete_object, Bucket=self.bucket, Key=clean_key)
        return True


__all__ = ["S3Storage"]
