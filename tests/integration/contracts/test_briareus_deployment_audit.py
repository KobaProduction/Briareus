from __future__ import annotations

import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from scripts import deployment_audit as audit

BASE = "a" * 40
HEAD = "b" * 40
API = "services/control-panel/api"
HAND = "services/hands/serena"
ENGINE = "engines/serena"
OWNERS = {
    API: audit.Owner(API, (API + "/**", "shared/hand-core/**")),
    HAND: audit.Owner(HAND, (HAND + "/**", "shared/hand-core/**")),
    ENGINE: audit.Owner(ENGINE, (ENGINE + "/**",)),
}


def application(owner: str, **extra: object) -> dict[str, object]:
    return {
        "uuid": owner,
        "name": owner,
        "git_repository": "KobaProduction/Briareus",
        "git_branch": "v1",
        "base_directory": "/" + owner,
        "watch_paths": owner + "/**",
        "docker_compose_location": "/docker-compose.coolify.yaml",
        "environment_id": 15,
        "destination_id": 9,
        "is_auto_deploy_enabled": True,
        **extra,
    }


def history(*, webhook: bool, complete: bool = True) -> dict[str, object]:
    return {
        "complete": complete,
        "deployments": [
            {"commit": HEAD, "is_webhook": webhook, "is_api": not webhook, "status": "finished"}
        ],
    }


class DeploymentAuditContracts(unittest.TestCase):
    def report(
        self,
        changed: set[str],
        *,
        introduced: set[str] | None = None,
        apps: list[dict[str, object]] | None = None,
        histories: dict[str, object] | None = None,
    ) -> dict[str, object]:
        return audit.audit(
            {
                "applications": apps
                if apps is not None
                else [application(name) for name in OWNERS],
                "histories": histories if histories is not None else {},
            },
            OWNERS,
            audit.Changes(BASE, HEAD, frozenset(changed), frozenset(introduced or changed)),
        )

    def rows(self, result: dict[str, object]) -> dict[str, dict[str, object]]:
        rows = audit.sequence(result["applications"], "results")
        return {str(row["uuid"]): row for row in (audit.mapping(item, "row") for item in rows)}

    def test_owner_and_engine_watches_are_independent(self) -> None:
        for selected in OWNERS:
            rows = self.rows(self.report({selected + "/src/main.rs"}))
            self.assertEqual(
                [name for name, row in rows.items() if row["net_owner_change"]], [selected]
            )

    def test_docs_only_unexpected_webhook_and_manual_are_distinct(self) -> None:
        report = self.report(
            {"docs/core/runtime.md"},
            histories={HAND: history(webhook=True), ENGINE: history(webhook=False)},
        )
        rows = self.rows(report)
        self.assertIn("unexpected_webhook", rows[HAND]["errors"])
        self.assertEqual(rows[ENGINE]["errors"], [])
        self.assertEqual(report["error_count"], 1)

    def test_shared_library_consumers_do_not_become_watchers(self) -> None:
        rows = self.rows(self.report({"shared/hand-core/src/lib.rs"}))
        self.assertTrue(rows[API]["dependency_consumer_candidate"])
        self.assertTrue(rows[HAND]["dependency_consumer_candidate"])
        self.assertFalse(rows[ENGINE]["dependency_consumer_candidate"])
        self.assertFalse(any(row["net_owner_change"] for row in rows.values()))

    def test_multiple_owner_change_and_range_only_are_separate(self) -> None:
        rows = self.rows(
            self.report(
                {API + "/src/main.rs", ENGINE + "/Dockerfile"},
                introduced={API + "/src/main.rs", ENGINE + "/Dockerfile", HAND + "/src/main.rs"},
                histories={HAND: history(webhook=True)},
            )
        )
        self.assertTrue(rows[API]["net_owner_change"])
        self.assertTrue(rows[ENGINE]["net_owner_change"])
        self.assertFalse(rows[HAND]["net_owner_change"])
        self.assertIn("range_only_watch_match", rows[HAND]["unverified"])
        self.assertEqual(rows[HAND]["errors"], [])

    def test_invalid_configuration_and_duplicate_destinations(self) -> None:
        report = self.report(
            set(),
            apps=[
                application(HAND, watch_paths="services/**", git_branch="other"),
                application(HAND, uuid="second", is_auto_deploy_enabled=False),
                application(ENGINE, docker_compose_location="/compose.yaml"),
                application(API, git_repository="https://github.com/other/project.git"),
            ],
        )
        rows = self.rows(report)
        self.assertEqual(report["excluded_other_repositories"], 1)
        self.assertEqual(rows[HAND]["errors"], ["wrong_branch", "wrong_watch_paths"])
        self.assertIn("duplicate_owner_on_destination", rows["second"]["errors"])
        self.assertIn("auto_deploy_disabled", rows["second"]["errors"])
        self.assertEqual(rows[ENGINE]["errors"], ["wrong_compose_location"])

    def test_explicit_installation_scope_detects_repository_drift(self) -> None:
        snapshot = {
            "selected_application_ids": [HAND],
            "applications": [application(HAND, git_repository="wrong/repo"), application(API)],
        }
        changes = audit.Changes(BASE, HEAD, frozenset(), frozenset())
        rows = self.rows(audit.audit(snapshot, OWNERS, changes))
        self.assertIn("wrong_repository", rows[HAND]["errors"])
        self.assertNotIn(API, rows)
        with self.assertRaisesRegex(ValueError, "missing from inventory"):
            audit.audit({**snapshot, "selected_application_ids": [ENGINE]}, OWNERS, changes)

    def test_missing_history_never_implies_no_deployment(self) -> None:
        changed = {HAND + "/src/main.rs"}
        for complete in (True, False):
            rows = self.rows(
                self.report(changed, histories={HAND: {"complete": complete, "deployments": []}})
            )
            if complete:
                self.assertIn("missing_expected_webhook", rows[HAND]["errors"])
            else:
                self.assertIn("expected_webhook_not_verified", rows[HAND]["unverified"])
                self.assertEqual(rows[HAND]["errors"], [])
        rows = self.rows(
            self.report(
                changed,
                apps=[application(HAND, is_auto_deploy_enabled=None)],
                histories={HAND: {"complete": True, "deployments": []}},
            )
        )
        self.assertIn("auto_deploy_unverified", rows[HAND]["unverified"])
        self.assertEqual(rows[HAND]["errors"], [])

    def test_expected_webhook_without_success_is_not_complete_acceptance(self) -> None:
        rows = self.rows(
            self.report(
                {HAND + "/src/main.rs"},
                histories={
                    HAND: {
                        "complete": True,
                        "deployments": [
                            {"commit": HEAD, "is_webhook": True, "status": "in_progress"}
                        ],
                    }
                },
            )
        )
        self.assertIn("expected_deployment_not_finished", rows[HAND]["unverified"])
        self.assertIn("runtime_identity_unverified", rows[HAND]["unverified"])

    def test_runtime_identity_requires_verified_window_and_distinguishes_changes(self) -> None:
        before = [{"container_id": "container-before", "image_id": "image-before"}]
        after = [{"container_id": "container-after", "image_id": "image-before"}]
        observation = {"before": before, "after": after, "window_verified": True}
        self.assertEqual(
            audit.runtime_report(observation, False), (["unaffected_runtime_changed"], [], False)
        )
        self.assertEqual(audit.runtime_report(observation, True), ([], [], False))
        self.assertEqual(
            audit.runtime_report({**observation, "window_verified": False}, False),
            ([], ["runtime_identity_unverified"], None),
        )
        self.assertEqual(
            audit.runtime_report({**observation, "after": before}, False), ([], [], True)
        )

    def test_ci_selects_audit_contract_on_tool_change(self) -> None:
        from scripts.ci_plan import plan

        self.assertIn(
            "test_briareus_deployment_audit",
            plan(["scripts/deployment_audit.py"])["contract_modules"],
        )

    def test_real_owner_catalog_includes_separate_engine(self) -> None:
        source = audit.owners()
        self.assertIn(HAND, source)
        self.assertIn(ENGINE, source)
        self.assertEqual(source[ENGINE].dependencies, (ENGINE + "/**",))


class GitRangeContracts(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.git("init", "-b", "v1")
        self.git("config", "user.name", "Contract Fixture")
        self.git("config", "user.email", "fixture@example.invalid")
        self.git("config", "commit.gpgsign", "false")
        self.git("config", "core.hooksPath", str(self.root / ".git" / "hooks"))
        self.write("docs/README.md", "original")
        self.write(HAND + "/src/file.rs", "original")
        self.base = self.commit("base")

    def git(self, *args: str) -> str:
        return (
            subprocess.check_output(
                ["git", "-C", str(self.root), *args],
                stderr=subprocess.PIPE,
                timeout=10,
            )
            .decode()
            .strip()
        )

    def write(self, name: str, value: str) -> None:
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(value, encoding="utf-8")

    def commit(self, message: str) -> str:
        self.git("add", "-A")
        self.git("commit", "-m", message)
        return self.git("rev-parse", "HEAD")

    def test_merge_uses_already_published_parent_and_rename_includes_both_paths(self) -> None:
        self.git("switch", "-c", "documentation")
        self.write("docs/README.md", "new docs")
        self.commit("docs")
        self.git("switch", "v1")
        self.write(API + "/src/new.rs", "already deployed")
        published = self.commit("published")
        self.git("switch", "documentation")
        self.git("merge", "--no-ff", "-m", "merge release", "v1")
        merged = self.git("rev-parse", "HEAD")
        with patch.object(audit, "ROOT", self.root):
            changes = audit.read_changes(published, merged)
        self.assertEqual(changes.net, frozenset({"docs/README.md"}))
        self.assertEqual(changes.introduced, changes.net)
        self.write(ENGINE + "/file.rs", "original")
        (self.root / (HAND + "/src/file.rs")).unlink()
        renamed = self.commit("move owner file")
        with patch.object(audit, "ROOT", self.root):
            changes = audit.read_changes(merged, renamed)
        self.assertEqual(changes.net, frozenset({HAND + "/src/file.rs", ENGINE + "/file.rs"}))

    def test_multi_commit_revert_still_records_possible_watch_match(self) -> None:
        self.write(HAND + "/src/file.rs", "changed")
        self.commit("change")
        self.write(HAND + "/src/file.rs", "original")
        self.write("docs/README.md", "new")
        head = self.commit("restore")
        with patch.object(audit, "ROOT", self.root):
            changes = audit.read_changes(self.base, head)
            self.assertNotIn(HAND + "/src/file.rs", changes.net)
            self.assertIn(HAND + "/src/file.rs", changes.introduced)
            self.write("dirty", "not part of release")
            with self.assertRaisesRegex(ValueError, "clean worktree"):
                audit.read_changes(self.base, head)
