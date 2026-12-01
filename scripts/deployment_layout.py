"""Discover independent deployment owners from their canonical Compose files."""

from __future__ import annotations

import os
import re
from dataclasses import dataclass
from pathlib import Path
from typing import Literal

ROOT = Path(__file__).resolve().parents[1]
ENTRYPOINT = "docker-compose.yaml"
_IGNORED = {"node_modules", "target", "build", "dist", "__pycache__", "venv"}
Runtime = Literal["python", "native", "compose"]


def compose_files(directory: Path) -> tuple[Path, ...]:
    """Stop at owner boundaries; never discover caches or follow symlinks."""
    result: list[Path] = []
    for current, dirs, files in os.walk(directory, followlinks=False):
        owner = Path(current)
        dirs[:] = sorted(
            name
            for name in dirs
            if not name.startswith(".") and name not in _IGNORED and not (owner / name).is_symlink()
        )
        if ENTRYPOINT in files:
            path = owner / ENTRYPOINT
            if path.is_symlink() or not path.is_file():
                raise ValueError(f"Invalid deployment entrypoint: {path}")
            result.append(path)
            dirs.clear()
    return tuple(sorted(result))


def owner_directories(root: Path = ROOT) -> tuple[Path, ...]:
    return tuple(path.parent for path in compose_files(root / "services"))


def fixture_paths(root: Path = ROOT) -> tuple[Path, ...]:
    return compose_files(root / "tests/fixtures")


@dataclass(frozen=True, slots=True)
class DeploymentOwner:
    name: str
    compose: Path
    runtime: Runtime

    @property
    def directory(self) -> Path:
        return self.compose.parent

    @property
    def dockerfile(self) -> Path | None:
        return self.directory / "Dockerfile" if self.runtime != "compose" else None

    @property
    def source_owners(self) -> tuple[Path, ...]:
        if self.runtime != "python":
            return ()
        return tuple(sorted(path.parent for path in self.directory.glob("src/*/__init__.py")))

    def watch_paths(self, root: Path = ROOT) -> tuple[str, ...]:
        return (self.directory.relative_to(root).as_posix() + "/**",)


def runtime_type(directory: Path) -> Runtime:
    python = (directory / "pyproject.toml").is_file()
    native = (directory / "Cargo.toml").is_file()
    if python and native:
        # A library-only Rust migration may coexist with the deployed Python
        # service. The actual owner image decides which runtime is deployed.
        recipe = (directory / "Dockerfile").read_text(encoding="utf-8")
        if "# BEGIN BRIAREUS PYTHON RUNTIME" in recipe:
            return "python"
        if re.search(r"^FROM rust:", recipe, re.MULTILINE):
            return "native"
        raise ValueError(f"Ambiguous deployed runtime: {directory}")
    if native:
        return "native"
    return "python" if python else "compose"


def discover_services(root: Path = ROOT) -> tuple[DeploymentOwner, ...]:
    # Use the existing Compose reader; filesystem discovery itself is stdlib-only.
    if __package__:
        from .compose_portable import mapping, read
    else:
        from compose_portable import mapping, read

    result: list[DeploymentOwner] = []
    names: set[str] = set()
    for path in compose_files(root / "services"):
        keys = tuple(mapping(read(path).get("services")))
        if not keys:
            raise ValueError(f"Empty deployment owner: {path}")
        name = keys[0].removesuffix("-mcp-hand") if len(keys) == 1 else path.parent.name
        if not re.fullmatch(r"[a-z][a-z0-9-]*", name) or name in names:
            raise ValueError(f"Invalid or duplicate deployment identity: {name} ({path})")
        names.add(name)
        result.append(DeploymentOwner(name, path, runtime_type(path.parent)))
    if not result:
        raise ValueError("No service deployment directories found")
    return tuple(result)
