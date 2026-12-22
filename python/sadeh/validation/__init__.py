"""Clean, fast schema validation for Sadeh request payloads.

Example:
    from sadeh.validation import Schema, fields

    user_schema = Schema({
        "name": fields.string(required=True, min_length=2),
        "email": fields.email(required=True),
        "age": fields.integer(min=18),
    })
    data = user_schema.validate(req.body)
"""

from __future__ import annotations

import math
import re
from typing import Any, Callable, Iterable

from sadeh.errors import SadehError

_EMAIL_RE = re.compile(r"^[A-Za-z0-9.!#$%&'*+/=?^_`{|}~-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+$")
_MISSING = object()


class ValidationError(SadehError, ValueError):
    """Raised when input fails `Schema.validate(...)`."""

    def __init__(self, errors: dict[str, Any], message: str = "Validation failed") -> None:
        super().__init__(message)
        self.errors = errors

    def to_dict(self) -> dict[str, Any]:
        return {"error": str(self), "details": self.errors}


class Field:
    """Base field validator with common required/default/nullable/choices/custom rules."""

    def __init__(
        self,
        *,
        required: bool = False,
        default: Any = _MISSING,
        nullable: bool = False,
        choices: Iterable[Any] | None = None,
        validator: Callable[[Any], Any] | None = None,
    ) -> None:
        self.required = required
        self.default = default
        self.nullable = nullable
        self.choices = tuple(choices) if choices is not None else None
        self.validator = validator

    def _validate_value(self, value: Any) -> Any:
        return value

    def validate(self, value: Any) -> Any:
        if value is None:
            if self.nullable:
                return None
            raise ValueError("must not be null")
        coerced = self._validate_value(value)
        if self.choices is not None and coerced not in self.choices:
            raise ValueError(f"must be one of {list(self.choices)!r}")
        if self.validator is not None:
            result = self.validator(coerced)
            if result is False:
                raise ValueError("failed custom validation")
            if result is not None and result is not True:
                coerced = result
        return coerced


class StringField(Field):
    def __init__(
        self,
        *,
        min_length: int | None = None,
        max_length: int | None = None,
        pattern: str | re.Pattern[str] | None = None,
        trim: bool = False,
        **kwargs: Any,
    ) -> None:
        super().__init__(**kwargs)
        self.min_length = min_length
        self.max_length = max_length
        self.pattern = re.compile(pattern) if isinstance(pattern, str) else pattern
        self.trim = trim

    def _validate_value(self, value: Any) -> str:
        if not isinstance(value, str):
            raise ValueError("must be a string")
        out = value.strip() if self.trim else value
        if self.min_length is not None and len(out) < self.min_length:
            raise ValueError(f"length must be at least {self.min_length}")
        if self.max_length is not None and len(out) > self.max_length:
            raise ValueError(f"length must be at most {self.max_length}")
        if self.pattern is not None and not self.pattern.search(out):
            raise ValueError("does not match required format")
        return out


class EmailField(StringField):
    def __init__(self, **kwargs: Any) -> None:
        kwargs.setdefault("trim", True)
        kwargs.setdefault("max_length", 254)
        super().__init__(**kwargs)

    def _validate_value(self, value: Any) -> str:
        out = super()._validate_value(value)
        if not _EMAIL_RE.match(out):
            raise ValueError("must be a valid email address")
        return out.lower()


class IntegerField(Field):
    def __init__(
        self,
        *,
        min: int | None = None,
        max: int | None = None,
        **kwargs: Any,
    ) -> None:
        super().__init__(**kwargs)
        self.min = min
        self.max = max

    def _validate_value(self, value: Any) -> int:
        # Reject bool explicitly because bool subclasses int in Python.
        if isinstance(value, bool) or not isinstance(value, int):
            raise ValueError("must be an integer")
        if self.min is not None and value < self.min:
            raise ValueError(f"must be >= {self.min}")
        if self.max is not None and value > self.max:
            raise ValueError(f"must be <= {self.max}")
        return value


class NumberField(Field):
    def __init__(
        self,
        *,
        min: float | None = None,
        max: float | None = None,
        **kwargs: Any,
    ) -> None:
        super().__init__(**kwargs)
        self.min = min
        self.max = max

    def _validate_value(self, value: Any) -> float | int:
        if isinstance(value, bool) or not isinstance(value, (int, float)):
            raise ValueError("must be a number")
        if isinstance(value, float) and not math.isfinite(value):
            raise ValueError("must be a finite number")
        if self.min is not None and value < self.min:
            raise ValueError(f"must be >= {self.min}")
        if self.max is not None and value > self.max:
            raise ValueError(f"must be <= {self.max}")
        return value


class BooleanField(Field):
    def _validate_value(self, value: Any) -> bool:
        if not isinstance(value, bool):
            raise ValueError("must be a boolean")
        return value


class ArrayField(Field):
    def __init__(
        self,
        items: Field | None = None,
        *,
        min_length: int | None = None,
        max_length: int | None = None,
        **kwargs: Any,
    ) -> None:
        super().__init__(**kwargs)
        self.items = items
        self.min_length = min_length
        self.max_length = max_length

    def _validate_value(self, value: Any) -> list[Any]:
        if not isinstance(value, list):
            raise ValueError("must be an array")
        if self.min_length is not None and len(value) < self.min_length:
            raise ValueError(f"must contain at least {self.min_length} item(s)")
        if self.max_length is not None and len(value) > self.max_length:
            raise ValueError(f"must contain at most {self.max_length} item(s)")
        if self.items is None:
            return list(value)
        out: list[Any] = []
        item_errors: dict[str, Any] = {}
        for idx, elem in enumerate(value):
            try:
                out.append(self.items.validate(elem))
            except ValidationError as exc:
                item_errors[str(idx)] = exc.errors
            except ValueError as exc:
                item_errors[str(idx)] = str(exc)
        if item_errors:
            raise ValidationError(item_errors, message="Array validation failed")
        return out


class ObjectField(Field):
    def __init__(
        self,
        schema: Schema | dict[str, Field],
        *,
        strip_unknown: bool = True,
        **kwargs: Any,
    ) -> None:
        super().__init__(**kwargs)
        self.schema = schema if isinstance(schema, Schema) else Schema(schema, strip_unknown=strip_unknown)

    def _validate_value(self, value: Any) -> dict[str, Any]:
        return self.schema.validate(value)


class Schema:
    """Validate mapping payloads against declared field definitions."""

    def __init__(
        self,
        definition: dict[str, Field],
        *,
        strip_unknown: bool = True,
    ) -> None:
        for name, field in definition.items():
            if not isinstance(field, Field):
                raise TypeError(f"schema field '{name}' must be a Field instance")
        self._fields = dict(definition)
        self.strip_unknown = strip_unknown

    def validate(self, payload: Any) -> dict[str, Any]:
        if not isinstance(payload, dict):
            raise ValidationError({"_body": "must be a JSON object"})

        result: dict[str, Any] = {}
        errors: dict[str, Any] = {}

        for name, field in self._fields.items():
            if name not in payload:
                if field.default is not _MISSING:
                    result[name] = field.default() if callable(field.default) else field.default
                elif field.required:
                    errors[name] = "is required"
                continue
            try:
                result[name] = field.validate(payload[name])
            except ValidationError as exc:
                errors[name] = exc.errors
            except ValueError as exc:
                errors[name] = str(exc)

        if not self.strip_unknown:
            for key, value in payload.items():
                if key not in self._fields:
                    result[key] = value
        else:
            # Known fields only — prevents mass-assignment bugs by default.
            pass

        if errors:
            raise ValidationError(errors)
        return result


class _FieldsNamespace:
    string = staticmethod(StringField)
    email = staticmethod(EmailField)
    integer = staticmethod(IntegerField)
    number = staticmethod(NumberField)
    boolean = staticmethod(BooleanField)
    array = staticmethod(ArrayField)
    object = staticmethod(ObjectField)


fields = _FieldsNamespace()

__all__ = [
    "Schema",
    "fields",
    "Field",
    "StringField",
    "EmailField",
    "IntegerField",
    "NumberField",
    "BooleanField",
    "ArrayField",
    "ObjectField",
    "ValidationError",
]
