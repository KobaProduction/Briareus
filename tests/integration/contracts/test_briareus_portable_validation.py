"""Cross-owner CI routing and native Compose validation contracts."""

from __future__ import annotations

import unittest
from pathlib import Path

from scripts.compose_yaml import yaml


class PortableComposeContracts(unittest.TestCase):
    def test_ci_installs_locked_dependencies_before_portable_compose(self) -> None:
        configuration = yaml.safe_load(Path(".github/workflows/ci.yaml").read_text())
        steps = configuration["jobs"]["test"]["steps"]
        setup = next(
            index
            for index, step in enumerate(steps)
            if str(step.get("uses", "")).startswith("astral-sh/setup-uv@")
        )
        sync = next(
            index
            for index, step in enumerate(steps)
            if str(step.get("run", "")).startswith("uv sync --frozen")
        )
        compose = next(
            index
            for index, step in enumerate(steps)
            if step.get("name") == "Validate Compose topology without Docker"
        )
        plan = next(index for index, step in enumerate(steps) if step.get("id") == "plan")
        discovery = next(
            index
            for index, step in enumerate(steps)
            if step.get("name") == "Verify Briareus image inputs and Watch Paths"
        )
        self.assertLess(setup, sync)
        self.assertLess(sync, discovery)
        self.assertLess(discovery, plan)
        self.assertLess(plan, compose)
        # Discovery reads YAML before a plan exists; dependency setup must not
        # depend on outputs from that later step.
        self.assertNotIn("if", steps[setup])
        self.assertNotIn("if", steps[sync])
        self.assertIn("--locked", steps[compose]["run"])
        self.assertIn("scripts/compose-native/Cargo.toml -- --validate", steps[compose]["run"])
        self.assertIn("steps.plan.outputs.compose == 'true'", steps[compose]["if"])

    def test_ci_runs_native_renderer_and_contracts(self) -> None:
        configuration = yaml.safe_load(Path(".github/workflows/ci.yaml").read_text())
        steps = configuration["jobs"]["test"]["steps"]
        native = next(
            step for step in steps if step.get("name") == "Validate native Compose renderer"
        )
        self.assertIn("cargo test --locked", native["run"])
        self.assertIn("scripts/compose-native/Cargo.toml", native["run"])
        self.assertIn("-- --check", native["run"])
