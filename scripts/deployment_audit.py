"""Read-only comparison of Coolify inventory/history with source-owned V1 watches."""

from __future__ import annotations

import argparse
import fnmatch
import json
import re
import subprocess
from dataclasses import dataclass
from pathlib import Path
from typing import cast

from scripts.briareus_catalog import dependency_paths
from scripts.deployment_layout import compose_files, discover_services

ROOT = Path(__file__).resolve().parents[1]
REPOSITORY = "kobaproduction/briareus"
MAX_COMMITS = 1000


@dataclass(frozen=True)
class Owner:
    directory: str
    dependencies: tuple[str, ...]

    @property
    def watch(self) -> str:
        return self.directory + "/**"


@dataclass(frozen=True)
class Changes:
    base: str
    head: str
    net: frozenset[str]
    introduced: frozenset[str]


def owners() -> dict[str, Owner]:
    result = {
        owner.directory.relative_to(ROOT).as_posix(): Owner(
            owner.directory.relative_to(ROOT).as_posix(), dependency_paths(owner)
        )
        for owner in discover_services(ROOT)
    }
    engines = ROOT / "engines"
    if engines.is_dir():
        for path in compose_files(engines):
            name = path.parent.relative_to(ROOT).as_posix()
            result[name] = Owner(name, (name + "/**",))
    return result


def git(*args: str) -> bytes:
    return subprocess.check_output(
        ["git", "-C", str(ROOT), *args], stderr=subprocess.PIPE, timeout=30
    )


def ancestor(base: str, head: str) -> bool:
    result = subprocess.run(
        ["git", "-C", str(ROOT), "merge-base", "--is-ancestor", base, head],
        capture_output=True,
        timeout=30,
        check=False,
    )
    if result.returncode not in (0, 1):
        raise ValueError("Unable to establish Git ancestry")
    return result.returncode == 0


def paths(data: bytes) -> frozenset[str]:
    return frozenset(part.decode("utf-8") for part in data.split(b"\0") if part)


def diff_paths(base: str, head: str) -> frozenset[str]:
    # No rename detection: include both removed and added path names.
    return paths(git("diff", "--name-only", "-z", "--no-renames", base, head, "--"))


def read_changes(base: str, head: str) -> Changes:
    if not all(re.fullmatch(r"[a-f0-9]{40}", value) for value in (base, head)):
        raise ValueError("Use full lowercase Git commit SHAs")
    if git("rev-parse", "HEAD").decode().strip() != head:
        raise ValueError("Audit source must be checked out at the exact release head")
    if git("status", "--porcelain", "--untracked-files=normal"):
        raise ValueError("Audit source must have a clean worktree")
    if base == head:
        raise ValueError("Audit requires a nonempty push range")
    if not ancestor(base, head):
        raise ValueError("Non-fast-forward ranges require separate provider review")
    rows = (
        git("rev-list", "--parents", f"--max-count={MAX_COMMITS + 1}", f"{base}..{head}")
        .decode()
        .splitlines()
    )
    if len(rows) > MAX_COMMITS:
        raise ValueError("Push range exceeds the supported audit bound")
    net = diff_paths(base, head)
    introduced = set(net)
    for row in rows:
        commit, *parents = row.split()
        if not parents:
            raise ValueError("Unexpected root commit in an existing branch range")
        # A merge may have the already-deployed branch as its second parent.
        # Do not count changes already present in that parent as new.
        parent = parents[0]
        if len(parents) > 1:
            parent = next((p for p in parents if ancestor(base, p)), parent)
        introduced.update(diff_paths(parent, commit))
    return Changes(base, head, net, frozenset(introduced))


def mapping(value: object, label: str) -> dict[str, object]:
    if not isinstance(value, dict) or not all(isinstance(k, str) for k in value):
        raise ValueError(f"{label} must be a JSON object")
    return cast(dict[str, object], value)


def sequence(value: object, label: str) -> list[object]:
    if not isinstance(value, list):
        raise ValueError(f"{label} must be a JSON array")
    return cast(list[object], value)


def required_text(value: object, label: str) -> str:
    if not isinstance(value, str) or not value.strip() or len(value) > 1024:
        raise ValueError(f"Invalid {label}")
    return value


def selected_repository(value: object) -> bool:
    if not isinstance(value, str):
        return False
    return value.casefold().removeprefix("https://github.com/").removesuffix(".git") == REPOSITORY


def matches(paths: frozenset[str], patterns: tuple[str, ...]) -> bool:
    return any(fnmatch.fnmatchcase(path, pattern) for path in paths for pattern in patterns)


def config_errors(app: dict[str, object], owner: Owner | None) -> list[str]:
    errors: list[str] = []
    if app.get("git_branch") != "v1":
        errors.append("wrong_branch")
    if app.get("docker_compose_location") != "/docker-compose.coolify.yaml":
        errors.append("wrong_compose_location")
    if owner is None:
        errors.append("unknown_source_owner")
    elif app.get("watch_paths") != owner.watch:
        errors.append("wrong_watch_paths")
    if app.get("is_auto_deploy_enabled") is False:
        errors.append("auto_deploy_disabled")
    return errors


def deployment_cause(row: dict[str, object]) -> str:
    if row.get("is_webhook") is True:
        return "webhook"
    if row.get("is_api") is True:
        return "api"
    return "other"


def webhook_findings(
    release: list[dict[str, object]],
    direct: bool,
    possible: bool,
    complete: bool,
    automatic: object,
) -> tuple[list[str], list[str]]:
    webhooks = [row for row in release if row.get("is_webhook") is True]
    errors: list[str] = []
    unknown: list[str] = []
    if webhooks and not possible:
        errors.append("unexpected_webhook")
    if direct and not webhooks:
        if complete and automatic is True:
            errors.append("missing_expected_webhook")
        else:
            unknown.append("expected_webhook_not_verified")
    if direct and webhooks and not any(row.get("status") == "finished" for row in webhooks):
        unknown.append("expected_deployment_not_finished")
    return errors, unknown


def history_report(
    raw: object, changes: Changes, direct: bool, possible: bool, automatic: object
) -> tuple[list[str], list[str], list[dict[str, object]]]:
    if raw is None:
        return [], ["history_unavailable"], []
    history = mapping(raw, "application history")
    rows = [
        mapping(row, "deployment") for row in sequence(history.get("deployments"), "deployments")
    ]
    release = [row for row in rows if row.get("commit") == changes.head]
    complete = history.get("complete") is True
    errors, unknown = webhook_findings(release, direct, possible, complete, automatic)
    if possible and not direct:
        unknown.append("range_only_watch_match")
    if not complete:
        unknown.append("history_not_proven_complete")
    observed = [{"status": row.get("status"), "cause": deployment_cause(row)} for row in release]
    return errors, unknown, observed


def runtime_identity(raw: object) -> tuple[tuple[str, str], ...] | None:
    if raw is None:
        return None
    rows = sequence(raw, "runtime identity")
    if not rows:
        raise ValueError("Runtime identity must contain at least one container")
    pairs = []
    for item in rows:
        row = mapping(item, "container identity")
        container = required_text(row.get("container_id"), "container ID")
        image = required_text(row.get("image_id"), "image ID")
        pairs.append((container, image))
    if len(set(pairs)) != len(pairs) or len({pair[0] for pair in pairs}) != len(pairs):
        raise ValueError("Duplicate runtime container identity")
    return tuple(sorted(pairs))


def runtime_report(raw: object, affected: bool) -> tuple[list[str], list[str], bool | None]:
    if raw is None:
        return [], ["runtime_identity_unverified"], None
    data = mapping(raw, "runtime observation")
    before = runtime_identity(data.get("before"))
    after = runtime_identity(data.get("after"))
    if before is None or after is None or data.get("window_verified") is not True:
        return [], ["runtime_identity_unverified"], None
    same = before == after
    return (["unaffected_runtime_changed"] if not affected and not same else []), [], same


def selected_ids(data: dict[str, object]) -> set[str] | None:
    raw = data.get("selected_application_ids")
    if raw is None:
        return None
    ids = [required_text(value, "selected application UUID") for value in sequence(raw, "scope")]
    if not ids or len(ids) != len(set(ids)):
        raise ValueError("Selected application scope is empty or ambiguous")
    return set(ids)


def select_applications(data: dict[str, object]) -> tuple[list[dict[str, object]], int]:
    scope = selected_ids(data)
    seen: set[str] = set()
    selected: list[dict[str, object]] = []
    excluded = 0
    for raw in sequence(data.get("applications"), "applications"):
        app = mapping(raw, "application")
        uuid = required_text(app.get("uuid"), "application UUID")
        included = (
            uuid in scope if scope is not None else selected_repository(app.get("git_repository"))
        )
        if not included:
            excluded += 1
            continue
        if uuid in seen:
            raise ValueError("Duplicate application UUID")
        seen.add(uuid)
        selected.append(app)
    if scope is not None and scope != seen:
        raise ValueError("Selected application scope is missing from inventory")
    if not selected:
        raise ValueError("No matching Briareus applications in supplied inventory")
    return selected, excluded


def owner_matches(owner: Owner | None, changes: Changes) -> tuple[bool, bool, bool]:
    if owner is None:
        return False, False, False
    return (
        matches(changes.net, (owner.watch,)),
        matches(changes.introduced, (owner.watch,)),
        matches(changes.introduced, owner.dependencies),
    )


def application_report(
    app: dict[str, object],
    source: dict[str, Owner],
    changes: Changes,
    histories: dict[str, object],
    runtimes: dict[str, object],
    destinations: set[tuple[str, str, str]],
) -> dict[str, object]:
    uuid = required_text(app.get("uuid"), "application UUID")
    base = required_text(app.get("base_directory"), "base directory")
    owner = source.get(base.removeprefix("/")) if base.startswith("/") else None
    env = str(app.get("environment_id"))
    dest = str(app.get("destination_id"))
    errors = config_errors(app, owner)
    if not selected_repository(app.get("git_repository")):
        errors.append("wrong_repository")
    key = (env, dest, base)
    if key in destinations:
        errors.append("duplicate_owner_on_destination")
    destinations.add(key)
    if app.get("environment_id") is None or app.get("destination_id") is None:
        errors.append("missing_node_identity")
    automatic = app.get("is_auto_deploy_enabled")
    unknown = [] if isinstance(automatic, bool) else ["auto_deploy_unverified"]
    direct, possible, consumer = owner_matches(owner, changes)
    if consumer and not possible:
        unknown.append("shared_dependency_review_required")
    errors_history, unknown_history, observed = history_report(
        histories.get(uuid), changes, direct, possible, automatic
    )
    runtime_errors, runtime_unknown, identity_match = runtime_report(
        runtimes.get(uuid), possible or consumer
    )
    return {
        "name": required_text(app.get("name"), "application name"),
        "uuid": uuid,
        "environment_id": env,
        "destination_id": dest,
        "owner": base,
        "net_owner_change": direct,
        "introduced_owner_change": possible,
        "dependency_consumer_candidate": consumer,
        "observed_release_deployments": observed,
        "runtime_identity_match": identity_match,
        "errors": errors + errors_history + runtime_errors,
        "unverified": unknown + unknown_history + runtime_unknown,
    }


def audit(snapshot: object, source: dict[str, Owner], changes: Changes) -> dict[str, object]:
    data = mapping(snapshot, "snapshot")
    histories = mapping(data.get("histories", {}), "histories")
    runtimes = mapping(data.get("runtimes", {}), "runtimes")
    applications, excluded = select_applications(data)
    destinations: set[tuple[str, str, str]] = set()
    results = [
        application_report(app, source, changes, histories, runtimes, destinations)
        for app in applications
    ]
    return {
        "base": changes.base,
        "head": changes.head,
        "net_changed_paths": sorted(changes.net),
        "introduced_changed_paths": sorted(changes.introduced),
        "excluded_other_repositories": excluded,
        "applications": results,
        "error_count": sum(len(cast(list[str], row["errors"])) for row in results),
        "inventory_complete": data.get("inventory_complete") is True,
        "unverified_count": sum(len(cast(list[str], row["unverified"])) for row in results)
        + int(data.get("inventory_complete") is not True),
        "limitations": [
            "Dependency candidates use current source CI/build closure; "
            "they are not webhook watches.",
            "Range-only matches require provider-specific filtering evidence.",
            "History completeness and runtime identity must be independently established.",
            "Independent repositories require their own owner contracts.",
        ],
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--snapshot", type=Path, required=True)
    parser.add_argument("--base", required=True)
    parser.add_argument("--head", required=True)
    parser.add_argument("--require-complete", action="store_true")
    args = parser.parse_args()
    snapshot: object = json.loads(args.snapshot.read_text(encoding="utf-8"))
    report = audit(snapshot, owners(), read_changes(args.base, args.head))
    print(json.dumps(report, indent=2, ensure_ascii=False))
    if report["error_count"]:
        raise SystemExit(1)
    if args.require_complete and report["unverified_count"]:
        raise SystemExit(2)


if __name__ == "__main__":
    main()
