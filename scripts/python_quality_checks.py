"""Python-only lint/type/complexity validators; native quality gate owns policy."""

from __future__ import annotations

import argparse
import subprocess
from pathlib import Path

from complexipy import file_complexity

if __package__:
    from .ci_plan import full_plan
else:
    from ci_plan import full_plan

ROOT = Path(__file__).resolve().parents[1]


def git(*arguments: str) -> str:
    return subprocess.check_output(["git", *arguments], cwd=ROOT, text=True).strip()


def run(*arguments: str) -> None:
    subprocess.run(arguments, cwd=ROOT, check=True)


def tracked_inputs() -> list[Path]:
    names = git("ls-files", "--cached", "--others", "--exclude-standard", "-z").split("\0")
    return sorted({ROOT / name for name in names if name and (ROOT / name).is_file()})


def cognitive(paths: list[Path]) -> None:
    failures: list[str] = []
    for path in paths:
        limit = 30 if "tests" in path.relative_to(ROOT).parts else 15
        failures.extend(
            f"{path.relative_to(ROOT)}:{function.line_start}: "
            f"{function.name}: cognitive complexity {function.complexity} > {limit}"
            for function in file_complexity(str(path), no_ignore=True).functions
            if function.complexity > limit
        )
    if failures:
        raise ValueError("\n".join(failures))


def selected_paths(result: dict[str, object], key: str) -> list[str]:
    values = result[key]
    if not isinstance(values, list) or not all(isinstance(value, str) for value in values):
        raise ValueError(f"Invalid quality plan: {key}")
    return values


def static_checks(result: dict[str, object]) -> None:
    ruff = selected_paths(result, "ruff_paths")
    types = selected_paths(result, "mypy_paths")
    if ruff:
        run("uv", "run", "--frozen", "--no-env-file", "ruff", "check", *ruff)
        cognitive(python_paths(ruff))
    if types:
        run("uv", "run", "--frozen", "--no-env-file", "--group", "web", "mypy", *types)


def python_paths(selected: list[str]) -> list[Path]:
    prefixes = tuple(item.rstrip("/") + "/" for item in selected)
    return [
        path
        for path in tracked_inputs()
        if path.suffix == ".py"
        and (
            path.relative_to(ROOT).as_posix() in selected
            or path.relative_to(ROOT).as_posix().startswith(prefixes)
        )
    ]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--static-all", action="store_true")
    mode.add_argument("--cognitive-only", nargs="*", metavar="PATH")
    args = parser.parse_args()
    if args.static_all:
        static_checks(full_plan())
    else:
        cognitive(python_paths(args.cognitive_only))


if __name__ == "__main__":
    main()
