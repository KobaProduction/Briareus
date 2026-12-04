from __future__ import annotations

import hashlib
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

import httpx
from briareus_server.terminal.git_push import (
    GitPushRequest,
    execute_git_push,
    git_push_endpoint,
)
from briareus_server.terminal.manager import TerminalManager
from briareus_server.terminal.settings import TerminalSettings
from starlette.applications import Starlette
from starlette.routing import Route


class GitPushContracts(unittest.IsolatedAsyncioTestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.bare = self.root / "remote.git"
        self.project = self.root / "workspace/projects/repo"
        self.project.mkdir(parents=True)
        self.toolchain = self.root / "tools"
        self.toolchain.mkdir()
        tool = self.toolchain / "project-quality"
        tool.write_text("#!/bin/sh\nprintf '%s\\n' \"$@\" > quality-argv\ncat > quality-stdin\n")
        tool.chmod(0o700)
        self.manager = TerminalManager(
            TerminalSettings(
                workspace_root=self.root / "workspace",
                home=self.root / "home",
                path=f"{self.toolchain}:/usr/bin:/bin",
            )
        )
        self.git("init", "--bare", "--initial-branch=main", str(self.bare), cwd=self.root)
        self.git("init", "--initial-branch=main")
        self.git("config", "user.name", "Fixture")
        self.git("config", "user.email", "fixture@example.test")
        (self.project / "source").write_text("one")
        self.git("add", "source")
        self.git("commit", "-m", "fixture")
        self.git("remote", "add", "origin", self.bare.as_uri())
        self.hooks = self.project / ".git/hooks"
        self.hook = self.hooks / "pre-push"
        self.guard = self.hooks / "pre-push.briareus-guard"
        self.guard.write_text("#!/bin/sh\ncat >/dev/null\n")
        self.hook.write_text(
            "#!/bin/sh\nset -eu\n"
            "project-quality \"$@\" || { echo 'pre-push: project hook failed' >&2; exit 1; }\n"
            "test ! -f deny || { echo 'pre-push: denied' >&2; exit 1; }\n"
        )
        self.hook.chmod(0o700)
        self.guard.chmod(0o700)

    def git(self, *args: str, cwd: Path | None = None) -> str:
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update({"GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1"})
        return subprocess.run(
            ["git", *args],
            cwd=cwd or self.project,
            env=env,
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()

    def payload(self, provider: str, branch: str) -> GitPushRequest:
        prefix = f"koba.{provider}."
        key = "repository" if provider == "github" else "project"
        for name, value in (
            (key, "team/repo"),
            ("accountId", "fixture"),
            ("transportAuthorized", "true"),
        ):
            self.git("config", "--local", prefix + name, value)
        # A file remote exists only inside this isolated fixture. The public
        # wire validator independently rejects non-HTTP(S) URLs.
        return GitPushRequest.model_construct(
            provider=provider,
            account_id="fixture",
            repository="team/repo",
            destination="projects/repo",
            remote="origin",
            expected_url=self.bare.as_uri(),
            branch=branch,
            expected_head=self.git("rev-parse", "HEAD"),
            hook_mode="managed",
            expected_hook_sha256=hashlib.sha256(self.hook.read_bytes()).hexdigest(),
            expected_guard_sha256=hashlib.sha256(self.guard.read_bytes()).hexdigest(),
            expected_remote_sha="",
            set_upstream=False,
        )

    async def test_real_push_uses_server_path_and_preserves_hook_input(self) -> None:
        for provider in ("github", "gitlab"):
            payload = self.payload(provider, provider)
            self.assertEqual(
                await execute_git_push(self.manager, payload), {"kind": "ok", "exit_code": 0}
            )
            self.assertEqual(
                self.git("rev-parse", f"refs/heads/{provider}", cwd=self.bare),
                payload.expected_head,
            )
            self.assertIn(f"refs/heads/{provider}", (self.project / "quality-stdin").read_text())
            self.assertEqual(
                (self.project / "quality-argv").read_text().splitlines(),
                ["origin", self.bare.as_uri()],
            )
            (self.project / "deny").touch()
            denied = payload.model_copy(update={"branch": f"{provider}-denied"})
            self.assertEqual((await execute_git_push(self.manager, denied))["kind"], "hook")
            self.assertNotIn(f"refs/heads/{provider}-denied", self.git("show-ref", cwd=self.bare))
            (self.project / "deny").unlink()
            wrong = payload.model_copy(update={"account_id": "wrong"})
            self.assertEqual((await execute_git_push(self.manager, wrong))["kind"], "rejected")

    async def test_project_hooks_path_is_preserved_and_verified(self) -> None:
        payload = self.payload("github", "custom")
        custom = self.project / ".githooks"
        custom.mkdir()
        hook = custom / "pre-push"
        original = self.hook.read_bytes()
        hook.write_bytes(original)
        hook.chmod(0o755)
        self.git("config", "core.hooksPath", ".githooks")
        payload = payload.model_copy(
            update={
                "hook_mode": "project",
                "expected_guard_sha256": "",
            }
        )
        self.assertEqual((await execute_git_push(self.manager, payload))["kind"], "ok")
        self.assertEqual(hook.read_bytes(), original)
        self.assertEqual(self.git("config", "core.hooksPath"), ".githooks")
        hook.chmod(0o644)
        self.assertEqual((await execute_git_push(self.manager, payload))["kind"], "rejected")

    async def test_private_endpoint_rejects_untrusted_inputs_and_hook_changes(self) -> None:
        payload = self.payload("github", "test")
        data = payload.model_dump()
        app = Starlette(
            routes=[
                Route(
                    "/internal/git/push",
                    git_push_endpoint(self.manager, "fixture-token"),
                    methods=["POST"],
                )
            ]
        )
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=app), base_url="http://fixture"
        ) as client:
            response = await client.post("/internal/git/push", json=data)
            self.assertEqual(response.status_code, 401)
            headers = {"Authorization": "Bearer fixture-token"}
            response = await client.post("/internal/git/push", json=data, headers=headers)
            self.assertEqual(response.status_code, 422)
            data["expected_url"] = "https://example.test/team/repo.git"
            response = await client.post(
                "/internal/git/push", json={**data, "command": "echo bad"}, headers=headers
            )
            self.assertEqual(response.status_code, 422)
            response = await client.post(
                "/internal/git/push",
                json={**data, "destination": "projects/../repo"},
                headers=headers,
            )
            self.assertEqual(response.json(), {"kind": "rejected", "exit_code": None})
        self.guard.write_text("#!/bin/sh\nexit 0\n")
        self.assertEqual((await execute_git_push(self.manager, payload))["kind"], "rejected")
