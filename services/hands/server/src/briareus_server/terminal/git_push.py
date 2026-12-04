"""Private, typed Git push execution in the existing Server toolchain.

Provider selection, credentials and reserved-branch policy remain in the Rust
Hands. No arbitrary command, environment, provider token, or output is accepted
or returned by this endpoint.
"""

from __future__ import annotations

import hashlib
import hmac
import os
import shlex
from collections.abc import Awaitable, Callable
from pathlib import Path
from typing import Literal
from urllib.parse import urlsplit

from briareus_json_values import JsonObject
from pydantic import BaseModel, ConfigDict, Field, ValidationError, field_validator
from starlette.requests import Request
from starlette.responses import JSONResponse

from briareus_server.terminal.manager import TerminalError, TerminalManager

_PUSH_TIMEOUT_SECONDS = 600
_GIT_ENV = {
    "GIT_TERMINAL_PROMPT": "0",
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_CONFIG_GLOBAL": "/dev/null",
    "LC_ALL": "C",
}


class GitPushRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    provider: Literal["github", "gitlab"]
    account_id: str = Field(min_length=1, max_length=256)
    repository: str = Field(min_length=1, max_length=1024)
    destination: str = Field(min_length=1, max_length=4096)
    remote: str = Field(pattern=r"^[a-zA-Z0-9][a-zA-Z0-9._/-]*$", max_length=256)
    expected_url: str = Field(min_length=1, max_length=4096)
    branch: str = Field(min_length=1, max_length=1024)
    expected_head: str = Field(pattern=r"^[0-9a-f]{40}$")
    hook_mode: Literal["managed", "project"]
    expected_hook_sha256: str = Field(pattern=r"^(|[0-9a-f]{64})$")
    expected_guard_sha256: str = Field(pattern=r"^(|[0-9a-f]{64})$")
    expected_remote_sha: str = Field(pattern=r"^(|[0-9a-f]{40})$")
    set_upstream: bool

    @field_validator("expected_url")
    @classmethod
    def _https_remote(cls, value: str) -> str:
        url = urlsplit(value)
        if (
            url.scheme not in {"https", "http"}
            or not url.hostname
            or url.username is not None
            or url.password is not None
            or url.query
            or url.fragment
            or any(ord(char) < 33 for char in value)
        ):
            raise ValueError("provider remote must be a credential-free HTTP(S) URL")
        return value

    @field_validator("destination", "account_id", "repository", "branch")
    @classmethod
    def _no_controls(cls, value: str) -> str:
        if value != value.strip() or any(ord(char) < 32 or ord(char) == 127 for char in value):
            raise ValueError("invalid Git argument")
        return value


def _result(kind: str, code: int | None = None) -> JsonObject:
    return {"kind": kind, "exit_code": code}


def _failed(result: JsonObject) -> JsonObject | None:
    code = result.get("exit_code")
    exit_code = code if isinstance(code, int) else None
    if result.get("timed_out"):
        return _result("timeout", exit_code)
    if exit_code == 0:
        return None
    # Hook stderr is not trusted and may include secrets. Return only fixed
    # categories. A known project hook rejection must not trigger auth refresh.
    detail = str(result.get("stderr") or "").casefold()
    status = str(result.get("stdout") or "").casefold()
    if "pre-push: uv is required" in detail:
        kind = "missing_uv"
    elif "pre-push" in detail or "hook declined" in detail:
        kind = "hook"
    elif any(
        marker in detail
        for marker in (
            "fatal: authentication failed",
            "fatal: could not read username",
            "fatal: could not read password",
            "http basic: access denied",
            "invalid username or token",
        )
    ):
        kind = "auth"
    elif any(marker in detail or marker in status for marker in ("stale info", "non-fast-forward")):
        kind = "ref_rejected"
    else:
        kind = "failed"
    return _result(kind, exit_code)


def _hook_digest_matches(path: Path, digest: str) -> bool:
    if not digest:
        return not path.exists() and not path.is_symlink()
    return (
        path.is_file()
        and not path.is_symlink()
        and os.access(path, os.X_OK)
        and path.stat().st_size <= 65536
        and hashlib.sha256(path.read_bytes()).hexdigest() == digest
    )


class _GitPushExecution:
    def __init__(self, manager: TerminalManager, payload: GitPushRequest) -> None:
        self.manager = manager
        self.payload = payload
        self.parts = payload.destination.split("/")
        self.target = manager.workspace_root.joinpath(*self.parts)

    def valid_target(self) -> bool:
        parts = self.parts
        payload = self.payload
        if (
            len(parts) < 2
            or parts[0] != "projects"
            or any(part in {"", ".", ".."} or chr(92) in part for part in parts)
            or payload.branch.startswith("-")
            or (payload.provider == "github" and payload.expected_remote_sha)
        ):
            return False
        path = self.manager.workspace_root
        for part in parts:
            path = path / part
            if path.is_symlink():
                return False
        git_dir = path / ".git"
        return path.is_dir() and git_dir.exists() and not git_dir.is_symlink()

    async def git(self, args: list[str], deadline_seconds: int = 30) -> JsonObject:
        # The existing manager owns process groups, bounded output, caches and
        # toolchain. All arguments are fixed/typed and shell-quoted; the caller
        # cannot provide a command or environment.
        return await self.manager.terminal_exec(
            self.parts[1],
            shlex.join(["git", *args]),
            cwd="/".join(self.parts[2:]),
            env=_GIT_ENV,
            timeout_seconds=deadline_seconds,
            max_output_bytes=65536,
        )

    async def matches(self, args: list[str], expected: str) -> bool:
        result = await self.git(args)
        return (
            _failed(result) is None
            and not result.get("stdout_truncated")
            and str(result.get("stdout") or "").strip() == expected
        )

    def valid_common_dir(self, common: Path) -> bool:
        return (
            common.is_absolute()
            and common.name == ".git"
            and common.is_relative_to(self.manager.workspace_root)
            and self.target.is_relative_to(common.parent)
            and common.resolve() == common
        )

    async def hooks_match(self) -> bool:
        result = await self.git(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        if _failed(result) is not None or result.get("stdout_truncated"):
            return False
        common = Path(str(result.get("stdout") or "").strip())
        if not self.valid_common_dir(common):
            return False
        configured = await self.git(["config", "--get", "core.hooksPath"])
        if configured.get("timed_out") or configured.get("stdout_truncated"):
            return False
        hooks = common / "hooks"
        if configured.get("exit_code") == 0:
            hooks = self.target / str(configured.get("stdout") or "").strip()
        elif configured.get("exit_code") != 1:
            return False
        return self.hook_files_match(common, hooks, configured.get("exit_code") == 0)

    def hook_files_match(self, common: Path, hooks: Path, custom: bool) -> bool:
        payload = self.payload
        if not hooks.is_dir() or hooks.resolve() != hooks:
            return False
        if payload.hook_mode == "managed":
            return (
                hooks == common / "hooks"
                and bool(payload.expected_hook_sha256)
                and bool(payload.expected_guard_sha256)
                and _hook_digest_matches(hooks / "pre-push", payload.expected_hook_sha256)
                and _hook_digest_matches(
                    hooks / "pre-push.briareus-guard", payload.expected_guard_sha256
                )
            )
        return (
            custom
            and hooks.is_relative_to(self.target)
            and hooks != common / "hooks"
            and not payload.expected_guard_sha256
            and _hook_digest_matches(hooks / "pre-push", payload.expected_hook_sha256)
        )

    async def preflight(self) -> bool:
        payload = self.payload
        # Recheck the checkout/account binding and actual fetch/push remotes in
        # Server's process environment, not merely in the provider container.
        if not await self.matches(["rev-parse", "--show-toplevel"], str(self.target)):
            return False
        prefix = f"koba.{payload.provider}."
        resource_key = "repository" if payload.provider == "github" else "project"
        for key, value in (
            (resource_key, payload.repository),
            ("accountId", payload.account_id),
            ("transportAuthorized", "true"),
        ):
            if not await self.matches(["config", "--local", "--get", prefix + key], value):
                return False
        for push in (False, True):
            args = ["remote", "get-url", *(["--push"] if push else []), "--all", payload.remote]
            result = await self.git(args)
            remote = str(result.get("stdout") or "").strip()
            if (
                _failed(result) is not None
                or result.get("stdout_truncated")
                or remote.removesuffix(".git") != payload.expected_url.removesuffix(".git")
            ):
                return False
        return (
            await self.hooks_match()
            and await self.matches(["check-ref-format", "--branch", payload.branch], payload.branch)
            and await self.matches(["rev-parse", "HEAD"], payload.expected_head)
        )

    async def push(self) -> JsonObject:
        payload = self.payload
        ref = f"refs/heads/{payload.branch}"
        args = ["push", "--porcelain"]
        if payload.set_upstream:
            args.append("--set-upstream")
        if payload.expected_remote_sha:
            args.append(f"--force-with-lease={ref}:{payload.expected_remote_sha}")
        args.extend(["--", payload.remote, f"HEAD:{ref}"])
        result = await self.git(args, _PUSH_TIMEOUT_SECONDS)
        failure = _failed(result)
        if failure is not None:
            return failure
        # A success claim requires the intended SHA at the selected remote.
        if not await self.matches(
            ["ls-remote", "--refs", "--", payload.remote, ref],
            f"{payload.expected_head}\t{ref}",
        ):
            return _result("uncertain", 0)
        return _result("ok", 0)


async def execute_git_push(manager: TerminalManager, payload: GitPushRequest) -> JsonObject:
    operation = _GitPushExecution(manager, payload)
    try:
        if not operation.valid_target() or not await operation.preflight():
            return _result("rejected")
        return await operation.push()
    except TerminalError:
        return _result("rejected")
    except (OSError, TimeoutError):
        return _result("spawn")


def git_push_endpoint(
    manager: TerminalManager, service_token: str
) -> Callable[[Request], Awaitable[JSONResponse]]:
    async def endpoint(request: Request) -> JSONResponse:
        if not service_token or not hmac.compare_digest(
            request.headers.get("authorization", "").encode(),
            f"Bearer {service_token}".encode(),
        ):
            return JSONResponse({"error": "unauthorized"}, status_code=401)
        body = bytearray()
        async for chunk in request.stream():
            if len(body) + len(chunk) > 16384:
                return JSONResponse({"error": "invalid request"}, status_code=413)
            body.extend(chunk)
        try:
            payload = GitPushRequest.model_validate_json(body)
        except ValidationError:
            return JSONResponse({"error": "invalid request"}, status_code=422)
        return JSONResponse(await execute_git_push(manager, payload))

    return endpoint
