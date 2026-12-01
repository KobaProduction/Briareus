"""Reject stale dependency locks in independently deployable Python services."""

from __future__ import annotations

import argparse
import subprocess
from pathlib import Path

if __package__:
    from .deployment_layout import discover_services
else:
    from deployment_layout import discover_services

ROOT = Path(__file__).resolve().parents[1]


def project_paths() -> tuple[Path, ...]:
    paths: list[Path] = []
    for owner in discover_services(ROOT):
        directory = owner.directory
        if owner.runtime == "native":
            manifests = ("Cargo.toml", "Cargo.lock")
        elif owner.runtime == "python":
            manifests = ("pyproject.toml", "uv.lock")
            paths.append(directory)
        else:
            continue
        if not all((directory / name).is_file() for name in manifests):
            raise ValueError(f"Missing owned manifest/lock: {directory.relative_to(ROOT)}")
    return tuple(paths)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", type=Path, help="Validate one catalog-owned project")
    arguments = parser.parse_args()
    paths = project_paths()
    if arguments.project:
        selected = (ROOT / arguments.project).resolve()
        if selected not in paths:
            raise ValueError("Selected project must belong to an owned Python image")
        paths = (selected,)
    for owner in paths:
        subprocess.run(["uv", "lock", "--check", "--project", str(owner)], cwd=ROOT, check=True)
    print(f"Verified {len(paths)} service-owned dependency locks")


if __name__ == "__main__":
    main()
