"""Read YAML mappings for the remaining Python-owned catalog and contract checks."""

from __future__ import annotations

from importlib import import_module
from pathlib import Path
from typing import Protocol, cast


class YamlCodec(Protocol):
    def safe_load(self, stream: str) -> object: ...


yaml = cast(YamlCodec, import_module("yaml"))

ROOT = Path(__file__).resolve().parents[1]


def mapping(value: object) -> dict[str, object]:
    if not isinstance(value, dict) or not all(isinstance(key, str) for key in value):
        raise ValueError("Compose mapping must use string keys")
    return cast(dict[str, object], value)


def read(path: Path) -> dict[str, object]:
    source = path.resolve()
    if not source.is_file():
        raise ValueError("Compose model must reference an existing file")
    return mapping(yaml.safe_load(source.read_text(encoding="utf-8")))
