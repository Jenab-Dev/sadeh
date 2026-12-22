"""OpenAPI 3.1 document generation from explicit route metadata (no decorators)."""

from __future__ import annotations

import re
from typing import Any

from sadeh.validation import (
    ArrayField,
    BooleanField,
    EmailField,
    Field,
    IntegerField,
    NumberField,
    ObjectField,
    Schema,
    StringField,
)

_PARAM_RE = re.compile(r":([A-Za-z0-9_-]+)\??")


def _express_path_to_openapi(path: str) -> tuple[str, list[dict[str, Any]]]:
    params: list[dict[str, Any]] = []

    def _repl(match: re.Match[str]) -> str:
        name = match.group(1)
        params.append(
            {
                "name": name,
                "in": "path",
                "required": not match.group(0).endswith("?"),
                "schema": {"type": "string"},
            }
        )
        return "{" + name + "}"

    return _PARAM_RE.sub(_repl, path), params


def field_to_json_schema(field: Field) -> dict[str, Any]:
    """Convert a Sadeh validation `Field` into an OpenAPI 3.1 JSON Schema object."""
    schema: dict[str, Any]
    if isinstance(field, EmailField):
        schema = {"type": "string", "format": "email"}
    elif isinstance(field, StringField):
        schema = {"type": "string"}
        if field.min_length is not None:
            schema["minLength"] = field.min_length
        if field.max_length is not None:
            schema["maxLength"] = field.max_length
        if field.pattern is not None:
            schema["pattern"] = field.pattern.pattern
    elif isinstance(field, IntegerField):
        schema = {"type": "integer"}
        if field.min is not None:
            schema["minimum"] = field.min
        if field.max is not None:
            schema["maximum"] = field.max
    elif isinstance(field, NumberField):
        schema = {"type": "number"}
        if field.min is not None:
            schema["minimum"] = field.min
        if field.max is not None:
            schema["maximum"] = field.max
    elif isinstance(field, BooleanField):
        schema = {"type": "boolean"}
    elif isinstance(field, ArrayField):
        schema = {"type": "array"}
        if field.items is not None:
            schema["items"] = field_to_json_schema(field.items)
        if field.min_length is not None:
            schema["minItems"] = field.min_length
        if field.max_length is not None:
            schema["maxItems"] = field.max_length
    elif isinstance(field, ObjectField):
        schema = schema_to_json_schema(field.schema)
    else:
        schema = {}

    if field.choices is not None:
        schema["enum"] = list(field.choices)
    if field.nullable:
        if "type" in schema:
            schema["type"] = [schema["type"], "null"]
    return schema


def schema_to_json_schema(schema: Schema) -> dict[str, Any]:
    """Convert a Sadeh `Schema` into an OpenAPI 3.1 object schema."""
    props: dict[str, Any] = {}
    required: list[str] = []
    for name, field in schema._fields.items():
        props[name] = field_to_json_schema(field)
        if field.required:
            required.append(name)
    out: dict[str, Any] = {"type": "object", "properties": props}
    if required:
        out["required"] = required
    return out


def generate_openapi(
    app: Any,
    *,
    title: str = "Sadeh API",
    version: str = "1.0.0",
    description: str | None = None,
) -> dict[str, Any]:
    """Build an OpenAPI 3.1 specification dict from registered Sadeh routes."""
    paths: dict[str, dict[str, Any]] = {}
    for record in app.routes:
        if record.method == "ALL":
            methods = ["get", "post", "put", "patch", "delete"]
        else:
            methods = [record.method.lower()]

        oa_path, path_params = _express_path_to_openapi(record.path)
        meta = record.meta or {}
        path_item = paths.setdefault(oa_path, {})

        for method in methods:
            op: dict[str, Any] = {
                "responses": meta.get("responses") or {"200": {"description": "OK"}},
            }
            if meta.get("summary"):
                op["summary"] = meta["summary"]
            if meta.get("description"):
                op["description"] = meta["description"]
            if meta.get("tags"):
                op["tags"] = list(meta["tags"])
            if path_params:
                op["parameters"] = list(path_params)
            req_schema = meta.get("request_schema")
            if isinstance(req_schema, Schema) and method in {"post", "put", "patch"}:
                op["requestBody"] = {
                    "required": True,
                    "content": {
                        "application/json": {"schema": schema_to_json_schema(req_schema)}
                    },
                }
            path_item[method] = op

    spec: dict[str, Any] = {
        "openapi": "3.1.0",
        "info": {"title": title, "version": version},
        "paths": paths,
    }
    if description:
        spec["info"]["description"] = description
    return spec


__all__ = ["generate_openapi", "schema_to_json_schema", "field_to_json_schema"]
