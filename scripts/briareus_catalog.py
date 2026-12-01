"""Service ownership, package-level image inputs and private directory watch export."""

from __future__ import annotations

import argparse
import ast
import tomllib
from collections.abc import Iterable
from functools import lru_cache
from pathlib import Path

if __package__:
    from .compose_portable import mapping, read
    from .deployment_layout import DeploymentOwner, discover_services, owner_directories
else:
    from compose_portable import mapping, read
    from deployment_layout import DeploymentOwner, discover_services, owner_directories

ROOT = Path(__file__).resolve().parents[1]
EXPORT = ROOT / ".local/briareus-v1-coolify/watch-paths.txt"
BEGIN = "# BEGIN BRIAREUS SOURCE PACKAGES"
END = "# END BRIAREUS SOURCE PACKAGES"


@lru_cache
def source_roots() -> tuple[Path, ...]:
    shared = ("shared/*/src", "shared/*/*/src", "shared/*/*/*/src")
    roots = {directory / "src" for directory in owner_directories(ROOT)}
    roots.update(p for pattern in shared for p in ROOT.glob(pattern))
    return tuple(sorted(path for path in roots if path.is_dir()))


@lru_cache
def packages() -> dict[str, Path]:
    result = {}
    for source in source_roots():
        for package in source.iterdir():
            if not package.is_dir() or not (package / "__init__.py").is_file():
                continue
            if package.name in result:
                raise ValueError(f"Duplicate source package: {package.name}")
            result[package.name] = package
    return result


def module_file(module: str) -> Path | None:
    head, _, tail = module.partition(".")
    package = packages().get(head)
    if package is None:
        return None
    path = package.joinpath(*tail.split(".")) if tail else package
    if path.with_suffix(".py").is_file():
        return path.with_suffix(".py")
    init = path / "__init__.py"
    return init if init.is_file() else None


@lru_cache
def imports(path: Path) -> tuple[Path, ...]:
    tree = ast.parse(path.read_text(encoding="utf-8"))
    source = next(root for root in source_roots() if path.is_relative_to(root))
    package = path.relative_to(source).parts[:-1]
    found = set()
    for node in ast.walk(tree):
        for name in import_names(node, package, path):
            target = module_file(name)
            if target is not None:
                found.add(target)
    return tuple(sorted(found))


def require_resolved_import(name: str, path: Path) -> None:
    if name.partition(".")[0] in packages() and module_file(name) is None:
        raise ValueError(f"Unresolved first-party import in {path}: {name}")


def import_names(node: ast.AST, package: tuple[str, ...], path: Path) -> list[str]:
    if isinstance(node, ast.ImportFrom):
        prefix = package[: len(package) - node.level + 1] if node.level else ()
        module = ".".join((*prefix, *([node.module] if node.module else [])))
        require_resolved_import(module, path)
        return [module, *(module + "." + alias.name for alias in node.names)]
    if isinstance(node, ast.Import):
        names = [alias.name for alias in node.names]
        for name in names:
            require_resolved_import(name, path)
        return names
    return []


def package_owner(path: Path) -> Path:
    return next(package for package in packages().values() if path.is_relative_to(package))


@lru_cache
def source_packages(owners: tuple[str, ...]) -> tuple[Path, ...]:
    pending = [ROOT / owner for owner in owners]
    runtime = packages().get("briareus_service_runtime")
    if pending and runtime is not None:
        pending.append(runtime)
    result = set()
    while pending:
        package = pending.pop()
        if package in result:
            continue
        if not (package / "__init__.py").is_file():
            raise ValueError(f"Invalid source package: {package.relative_to(ROOT)}")
        result.add(package)
        for path in package.rglob("*.py"):
            pending.extend(package_owner(target) for target in imports(path))
    return tuple(sorted(result))


def source_closure(owner: Path) -> tuple[str, ...]:
    return owned_sources((owner.relative_to(ROOT).as_posix(),))


def owned_sources(owners: tuple[str, ...]) -> tuple[str, ...]:
    return tuple(
        sorted(
            path.relative_to(ROOT).as_posix()
            for package in source_packages(owners)
            for path in package.rglob("*.py")
        )
    )


def python_sources(owner: DeploymentOwner) -> tuple[Path, ...]:
    sources = source_packages(
        tuple(path.relative_to(ROOT).as_posix() for path in owner.source_owners)
    )
    for package in sources:
        if not (package.is_relative_to(ROOT / "shared") or package.is_relative_to(owner.directory)):
            raise ValueError(f"Cross-service source dependency: {owner.name} -> {package}")
    if owner.runtime == "python" and not owner.source_owners:
        raise ValueError(f"Missing Python source owner: {owner.directory}")
    return sources


def image_text(path: Path, sources: tuple[str, ...]) -> str:
    source = path.read_text(encoding="utf-8")
    block = "\n".join(
        [BEGIN, *(f"COPY {name} /app/src/{Path(name).name}" for name in sources), END]
    )
    if BEGIN in source:
        before, _, rest = source.partition(BEGIN)
        _, separator, after = rest.partition(END)
        if not separator:
            raise ValueError("Incomplete source package block")
        return before + block + after
    lines = [
        line for line in source.splitlines() if not (line.startswith("COPY ") and "/src/" in line)
    ]
    insertion = next(i for i, line in enumerate(lines) if line.startswith("ENV ASGI_APP="))
    lines[insertion:insertion] = block.splitlines()
    return "\n".join(lines) + "\n"


def watch_paths(owner: DeploymentOwner) -> tuple[str, ...]:
    return owner.watch_paths(ROOT)


def _cargo_dependencies(manifest: Path) -> tuple[Path, ...]:
    model = tomllib.loads(manifest.read_text(encoding="utf-8"))
    sections = [model, *mapping(model.get("target", {})).values()]
    result: set[Path] = set()
    for section in sections:
        for key in ("dependencies", "build-dependencies", "dev-dependencies"):
            for value in mapping(mapping(section).get(key, {})).values():
                if isinstance(value, dict) and isinstance(value.get("path"), str):
                    result.add((manifest.parent / value["path"]).resolve())
    return tuple(sorted(result))


def native_dependencies(owner: DeploymentOwner) -> tuple[Path, ...]:
    pending = [owner.directory]
    visited: set[Path] = set()
    while pending:
        directory = pending.pop()
        if directory in visited:
            continue
        if not (
            directory.is_relative_to(owner.directory) or directory.is_relative_to(ROOT / "shared")
        ):
            raise ValueError(f"Cross-service Cargo dependency: {owner.name} -> {directory}")
        visited.add(directory)
        pending.extend(_cargo_dependencies(directory / "Cargo.toml"))
    return tuple(sorted(path for path in visited if not path.is_relative_to(owner.directory)))


def compose_dependencies(owner: DeploymentOwner) -> tuple[Path, ...]:
    """The owned Compose resolver permits one level of local extends."""
    result: set[Path] = set()
    for service in mapping(read(owner.compose).get("services")).values():
        extension = mapping(service).get("extends")
        if extension is None:
            continue
        relative = mapping(extension).get("file")
        if not isinstance(relative, str):
            raise ValueError(f"Invalid Compose extension: {owner.compose}")
        dependency = (owner.directory / relative).resolve()
        if not dependency.is_relative_to(ROOT) or not dependency.is_file():
            raise ValueError(f"Invalid Compose dependency: {dependency}")
        if not dependency.is_relative_to(owner.directory):
            result.add(dependency.parent)
    return tuple(sorted(result))


def dependency_paths(owner: DeploymentOwner) -> tuple[str, ...]:
    """CI/build dependency closure, deliberately separate from Coolify watches."""
    directories = set(compose_dependencies(owner))
    if owner.runtime == "native":
        directories.update(native_dependencies(owner))
    elif owner.runtime == "python":
        directories.update(
            package.parent.parent
            for package in python_sources(owner)
            if package.is_relative_to(ROOT / "shared")
        )
    return (
        *watch_paths(owner),
        *(path.relative_to(ROOT).as_posix() + "/**" for path in sorted(directories)),
    )


def export_text(owners: Iterable[DeploymentOwner]) -> str:
    lines = [
        "Briareus V1 — private Coolify setup handout",
        "Branch: v1",
        "Only the owner directory is watched; shared updates require explicit consumer deployment.",
    ]
    for owner in owners:
        lines.extend(
            [
                "",
                f"[{owner.name}]",
                f"Base Directory: /{owner.directory.relative_to(ROOT).as_posix()}",
                "Compose Location: /docker-compose.coolify.yaml",
                "Watch Paths:",
                *watch_paths(owner),
            ]
        )
    return "\n".join(lines) + "\n"


def refresh(owners: Iterable[DeploymentOwner], *, check: bool, images: bool) -> None:
    source_roots.cache_clear()
    packages.cache_clear()
    imports.cache_clear()
    source_packages.cache_clear()
    stale: list[str] = []
    for owner in owners:
        dependency_paths(owner)
        if images and owner.runtime == "python":
            path = owner.dockerfile
            assert path is not None
            sources = tuple(p.relative_to(ROOT).as_posix() for p in python_sources(owner))
            expected = image_text(path, sources)
            if not check:
                path.write_text(expected, encoding="utf-8")
            elif path.read_text(encoding="utf-8") != expected:
                stale.append(path.relative_to(ROOT).as_posix())
    if stale:
        raise ValueError("Regenerate Briareus deployment inputs: " + ", ".join(stale))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--watch-only", action="store_true")
    parser.add_argument("--export", type=Path, help="Private handout under ignored .local")
    arguments = parser.parse_args()
    owners = discover_services(ROOT)
    refresh(owners, check=arguments.check, images=not arguments.watch_only)
    if arguments.export:
        target = arguments.export.resolve()
        if not target.is_relative_to(ROOT / ".local"):
            raise ValueError("Operator handout must stay in ignored .local directory")
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(export_text(owners), encoding="utf-8")
    print("Verified Briareus service ownership and directory watches.")


if __name__ == "__main__":
    main()
