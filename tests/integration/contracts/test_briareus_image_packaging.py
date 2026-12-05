from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

from briareus_dockerfiles import dockerignore, image_paths, standalone_dockerfile
from briareus_local import ensure_dependency_environment, runtime_values
from deployment_layout import discover_services

ROOT = next(
    parent for parent in Path(__file__).resolve().parents if (parent / "AGENTS.md").is_file()
)


class ImagePackagingContracts(unittest.TestCase):
    def test_each_python_image_has_the_current_self_contained_dependency_recipe(self) -> None:
        paths = image_paths()
        expected = tuple(
            owner.dockerfile for owner in discover_services(ROOT) if owner.runtime == "python"
        )
        self.assertEqual(set(paths), set(expected))
        for path in paths:
            with self.subTest(path=path.relative_to(ROOT)):
                source = path.read_text()
                owner = path.parent.relative_to(ROOT).as_posix()
                self.assertEqual(source, standalone_dockerfile(source, owner))
                self.assertIn(f"COPY {owner}/pyproject.toml {owner}/uv.lock ./", source)
                self.assertNotIn("COPY pyproject.toml uv.lock", source)
                self.assertNotIn("RUNTIME_BASE", source)
                self.assertEqual(
                    path.with_name(path.name + ".dockerignore").read_text(),
                    dockerignore(source, owner),
                )
                for copied in source.splitlines():
                    if copied.startswith("COPY ") and "/src/" in copied:
                        self.assertTrue((ROOT / copied.split()[1]).is_dir(), copied)

    def test_native_panel_api_includes_nested_rust_modules(self) -> None:
        owner = "services/control-panel/api"
        dockerfile = (ROOT / owner / "Dockerfile").read_text()
        context = (ROOT / owner / "Dockerfile.dockerignore").read_text().splitlines()
        self.assertIn(f"COPY {owner}/src/ {owner}/src/", dockerfile.splitlines())
        self.assertIn(f"!{owner}/src/**", context)
        self.assertIn("**/.env", context)
        self.assertIn("**/secrets/**", context)

    def test_radare2_hand_consumes_verified_engine_release(self) -> None:
        owner = ROOT / "services/hands/radare2"
        recipe = (owner / "Dockerfile").read_text()
        context = (owner / "Dockerfile.dockerignore").read_text()
        self.assertRegex(
            recipe,
            r"ADD --checksum=sha256:[0-9a-f]{64} "
            r"https://github\.com/KobaProduction/radare2/releases/download/"
            r"briareus-engine-[0-9a-f]{40}/radare2-briareus-linux-amd64-bookworm\.tar\.gz ",
        )
        self.assertIn("tar -xzf /tmp/radare2-engine.tar.gz -C /usr/local", recipe)
        self.assertIn("radare2-package-revisions.txt", recipe)
        self.assertIn("ARG CARGO_BUILD_JOBS=8", recipe)
        for build_only in ("AS engine-build", "make -j", "r2pm -i", "R2GHIDRA_COMMIT"):
            self.assertNotIn(build_only, recipe)
        for moved in ("native-patches/", "tests/native-engine/", "system-packages.txt"):
            self.assertNotIn(moved, context)
        self.assertFalse((owner / "native-patches").exists())
        self.assertFalse((owner / "tests/native-engine").exists())

    def test_git_providers_include_shellcheck_for_repository_hook_execution(self) -> None:
        """A repository pre-push hook may require ShellCheck, not only git itself."""
        for provider in ("github", "gitlab"):
            with self.subTest(provider=provider):
                dockerfile = ROOT / f"services/hands/svc/{provider}/Dockerfile"
                contents = dockerfile.read_text(encoding="utf-8")
                self.assertIn("apt-get install -y --no-install-recommends git shellcheck", contents)

    def test_local_configuration_is_repeatable_without_a_prebuilt_runtime_requirement(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "runtime.env"
            path.write_text("POSTGRES_PASSWORD=keep-this\n")
            ensure_dependency_environment(path)
            first = path.read_bytes()
            ensure_dependency_environment(path)
            self.assertEqual(path.read_bytes(), first)
            values = runtime_values(path)
            self.assertEqual(values["POSTGRES_PASSWORD"], "keep-this")
            self.assertNotIn("BRIAREUS_RUNTIME_BASE", values)
            self.assertNotIn("BRIAREUS_GHIDRA_ENGINE_TOKEN", values)
            self.assertNotIn("GHIDRA_MCP_URL", values)
            self.assertNotIn("GHIDRA_DIRECT_UPLOAD_URL", values)
