"""Validate deployment models without credentials, interpolation, or runtime effects."""

from __future__ import annotations

import argparse
import subprocess
from importlib import import_module
from pathlib import Path

if __package__:
    from .deployment_layout import fixture_paths, owner_directories
else:
    from deployment_layout import fixture_paths, owner_directories

ROOT = Path(__file__).resolve().parents[1]


def compose_paths() -> tuple[Path, ...]:
    paths = [ROOT / "docker-compose.yaml"]
    for directory in owner_directories(ROOT):
        paths.extend((directory / "docker-compose.yaml", directory / "docker-compose.coolify.yaml"))
    paths.extend(fixture_paths(ROOT))
    return tuple(paths)


def _validate_with_docker(paths: tuple[Path, ...]) -> None:
    for path in paths:
        subprocess.run(
            [
                "docker",
                "compose",
                "--file",
                str(path),
                "config",
                "--no-interpolate",
                "--no-env-resolution",
                "--no-path-resolution",
                "--quiet",
            ],
            cwd=ROOT,
            check=True,
        )
    print(f"Docker Compose validated {len(paths)} entrypoints")


def _validate_portable(paths: tuple[Path, ...]) -> None:
    module = "scripts.compose_portable" if __package__ else "compose_portable"
    resolver = import_module(module).resolve
    for path in paths:
        model = resolver(path)
        if not (isinstance(model.get("services"), dict) and model["services"]) and not (
            isinstance(model.get("include"), list) and model["include"]
        ):
            raise ValueError(f"Compose services/includes missing: {path}")
    print(f"Portable parser validated {len(paths)} Compose entrypoints (Docker not required)")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--docker", action="store_true", help="Use Docker Compose as an optional conformance check"
    )
    options = parser.parse_args()
    paths = compose_paths()
    if options.docker:
        _validate_with_docker(paths)
    else:
        _validate_portable(paths)


if __name__ == "__main__":
    main()
