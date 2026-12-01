"""Start both native Hand executables on loopback; verify MCP and runtime-policy parity.

No production endpoints or credentials are loaded. The local Panel/provider fixture
and both native processes are owned and stopped by this test.
"""

# Source roots must be registered before importing the monorepo adapters.
# ruff: noqa: E402
from __future__ import annotations

import asyncio
import json
import os
import runpy
import signal
import socket
import sys
import tempfile
import threading
from collections.abc import Iterable
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import cast
from urllib.request import urlopen

ROOT = Path(__file__).resolve().parents[3]
runner = runpy.run_path(str(ROOT / "tests/run_briareus_contracts.py"))
sys.path[:0] = [str(p) for p in (ROOT, *runner["source_roots"](), *runner["test_directories"]())]
from briareus_hand_runtime.hand_workflows import register_hand_workflow
from fastmcp import Client, FastMCP
from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import ExportTraceServiceRequest
from opentelemetry.proto.trace.v1.trace_pb2 import Span
from pydantic import BaseModel

POLICY = {
    "local_first_guidance": False,
    "local_git_transport_enabled": True,
    "remote_source_mutations_enabled": True,
}
REQUESTS: list[str] = []
SPANS: list[Span] = []
LOCK = threading.Lock()


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_: object) -> None:
        pass

    def do_GET(self) -> None:
        with LOCK:
            REQUESTS.append(self.path)
        if self.headers.get("Authorization") == "Bearer fixture-panel":
            if self.path.startswith("/internal/runtime-settings/"):
                return self.reply(POLICY)
            if self.path.startswith("/internal/accounts?provider="):
                provider = self.path.rsplit("=", 1)[-1]
                return self.reply({"accounts": [self.account(provider)], "count": 1})
            if self.path == "/internal/accounts/fixture/resolve?provider=gitlab":
                return self.reply(self.account("gitlab"))
        if (
            self.headers.get("PRIVATE-TOKEN") == "fixture-secret"
            and self.path == "/api/v4/projects/team%2Frepo"
        ):
            return self.reply(
                {"id": 7, "path_with_namespace": "team/repo", "visibility": "private"}
            )
        if self.path == "/api/v4/projects/denied%2Frepo":
            return self.reply({"message": "fixture denied"}, 403)
        if self.path.startswith("/api/v4/projects/team%2Frepo/repository/files/"):
            return self.reply({"message": "fixture missing"}, 404)
        self.send_error(404)
        return None

    def do_POST(self) -> None:
        raw = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        if self.path in ("/v1/traces", "/v1/metrics", "/v1/logs"):
            assert self.headers["Authorization"] == "Bearer fixture-collector"
            assert b"fixture-secret" not in raw
            if self.path == "/v1/traces":
                data = ExportTraceServiceRequest.FromString(raw)
                with LOCK:
                    SPANS.extend(
                        span
                        for resource in data.resource_spans
                        for scope in resource.scope_spans
                        for span in scope.spans
                    )
            self.send_response(200)
            self.send_header("Content-Type", "application/x-protobuf")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return None
        if self.path == "/api/v4/projects/team%2Frepo/repository/files/new.txt":
            assert self.headers["PRIVATE-TOKEN"] == "fixture-secret"
            assert json.loads(raw) == {
                "branch": "feature",
                "content": "new",
                "commit_message": "fixture",
            }
            return self.reply({"file_path": "new.txt", "branch": "feature"}, 201)
        self.send_error(404)
        return None

    def account(self, provider: str) -> dict[str, object]:
        return {
            "id": "fixture-id",
            "alias": "fixture",
            "provider": provider,
            "auth_type": "private_token" if provider == "gitlab" else "github_token",
            "base_url": f"http://127.0.0.1:{cast(ThreadingHTTPServer, self.server).server_port}",
            "credential": "fixture-secret",
            "enabled": True,
            "verify_tls": True,
        }

    def reply(self, body: object, status: int = 200) -> None:
        raw = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)


def port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def wire(items: Iterable[BaseModel]) -> list[dict[str, object]]:
    return [v.model_dump(mode="json", by_alias=True, exclude_none=True) for v in items]


async def reference(provider: str) -> dict[str, object]:
    mcp = FastMCP(provider)
    source = ROOT / f"services/hands/svc/{provider}/src/briareus_{provider}"
    register_hand_workflow(mcp, source, f"{provider}-repository-workflow", shared_publishing=True)
    async with Client(mcp) as c:
        tools = wire(await c.list_tools())
        resources = wire(await c.list_resources())
        templates = wire(await c.list_resource_templates())
        prompts = wire(await c.list_prompts())
        contents = {r["uri"]: wire(await c.read_resource(r["uri"])) for r in resources}
        result = await c.call_tool_mcp("read_project_workflow", {})
        prompt = await c.get_prompt("project_workflow", {})
        return {
            "tools": tools,
            "resources": resources,
            "templates": templates,
            "prompts": prompts,
            "contents": contents,
            "workflow": result.structured_content,
            "text": result.content[0].text,
            "prompt": prompt.model_dump(mode="json", by_alias=True, exclude_none=True),
        }


def health_bytes(url: str) -> bytes:
    with urlopen(url, timeout=1) as resp:
        return resp.read()


async def check_surface(
    c: Client, provider: str, expected: dict[str, object]
) -> dict[str, dict[str, object]]:
    actual = {t["name"]: t for t in wire(await c.list_tools())}
    baseline = json.loads(
        (ROOT / f"services/hands/svc/{provider}/tests/mcp_catalog.json").read_text()
    )["tools"]
    combined = {t["name"]: t for t in baseline + expected["tools"]}
    assert actual.keys() == combined.keys()
    for name, tool in actual.items():
        assert tool == combined[name], (provider, name, tool, combined[name])
    assert wire(await c.list_resources()) == expected["resources"]
    assert wire(await c.list_resource_templates()) == expected["templates"]
    assert wire(await c.list_prompts()) == expected["prompts"]
    for uri, contents in expected["contents"].items():
        assert wire(await c.read_resource(uri)) == contents, (provider, uri)
    result = await c.call_tool_mcp("read_project_workflow", {})
    assert result.structured_content == expected["workflow"]
    assert result.content[0].text == expected["text"]
    prompt = await c.get_prompt("project_workflow", {})
    assert prompt.description == expected["prompt"]["description"]
    assert wire(prompt.messages) == expected["prompt"]["messages"]
    # No path traversal or arbitrary resource resolution.
    try:
        await c.read_resource(f"skill://{provider}-repository-workflow/../../Cargo.toml")
    except Exception:
        pass
    else:
        raise AssertionError("resource traversal accepted")
    accounts = await c.call_tool_mcp("accounts", {})
    assert not accounts.is_error
    assert accounts.structured_content["count"] == 2
    assert "fixture-secret" not in json.dumps(accounts.structured_content)
    if provider == "gitlab":
        data = await c.call_tool_mcp(
            "project_status", {"account_id": "fixture", "project": "team/repo"}
        )
        assert data.structured_content == {
            "account_id": "fixture-id",
            "project": {
                "id": 7,
                "path_with_namespace": "team/repo",
                "visibility": "private",
            },
        }
        denied = await c.call_tool_mcp(
            "project_status", {"account_id": "fixture", "project": "denied/repo"}
        )
        assert denied.is_error
        created = await c.call_tool_mcp(
            "put_file",
            {
                "account_id": "fixture",
                "project": "team/repo",
                "path": "new.txt",
                "content": "new",
                "branch": "feature",
                "commit_message": "fixture",
            },
        )
        assert not created.is_error, created.content
        assert created.structured_content["operation"] == "create"

    return actual


async def check_policy(c: Client, actual: dict[str, dict[str, object]]) -> None:
    # Change policy on the same connection. No account resolution or
    # provider request is allowed when a write is disabled.
    POLICY.update(
        local_first_guidance=True,
        local_git_transport_enabled=False,
        remote_source_mutations_enabled=False,
    )
    changed = {t.name: t.description for t in await c.list_tools()}
    assert changed["create_branch"] != actual["create_branch"]["description"]
    with LOCK:
        start = len(REQUESTS)
    for name, args in [
        (
            "create_branch",
            {
                "account_id": "fixture",
                "repository": "team/repo",
                "branch": "feature",
            },
        ),
        (
            "authorize_local_git",
            {
                "account_id": "fixture",
                "repository": "team/repo",
                "destination": "projects/repo",
            },
        ),
        (
            "push_local_git",
            {
                "account_id": "fixture",
                "repository": "team/repo",
                "destination": "projects/repo",
            },
        ),
    ]:
        denied = await c.call_tool_mcp(name, args)
        assert denied.is_error, name
    with LOCK:
        assert all(x.startswith("/internal/runtime-settings/") for x in REQUESTS[start:]), REQUESTS[
            start:
        ]
    public = await c.call_tool_mcp(
        "fork_repository",
        {
            "account_id": "public",
            "repository": "team/repo",
            "namespace": "team",
            "name": "copy",
        },
    )
    assert public.is_error


def check_spans() -> None:
    def attrs(span: Span) -> dict[str, int | str]:
        return {
            a.key: a.value.int_value if a.value.HasField("int_value") else a.value.string_value
            for a in span.attributes
        }

    with LOCK:
        spans = list(SPANS)
    tools = [s for s in spans if s.name in ("mcp.tool.project_status", "mcp.tool.put_file")]
    # Each actual HTTP exchange is a child of the invocation and
    # has its own HTTP outcome, including an allowed 404.
    for name, tool_status, statuses in [
        ("mcp.tool.project_status", 0, [200]),
        ("mcp.tool.project_status", 2, [403, 403]),
        ("mcp.tool.put_file", 0, [404, 201]),
    ]:
        matches = [s for s in tools if s.name == name and s.status.code == tool_status]
        assert len(matches) == 1, (name, tool_status, len(matches))
        parent = matches[0]
        children = [
            s
            for s in spans
            if s.trace_id == parent.trace_id
            and s.parent_span_id == parent.span_id
            and s.name == "provider.gitlab.http"
        ]
        assert sorted(attrs(c)["http.response.status_code"] for c in children) == sorted(
            statuses
        ), (name, statuses, children)
        for child in children:
            status = attrs(child)["http.response.status_code"]
            assert child.status.code == (2 if status >= 400 else 0)
            if status >= 400:
                assert attrs(child)["error.type"] == str(status)
    print("gitlab OTLP: 200, 403, handled 404 + 201; correct parent trace and error status PASS")


async def main() -> None:
    panel = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=panel.serve_forever)
    thread.start()
    processes = []
    try:
        for provider in ("github", "gitlab"):
            p = port()
            binary = Path(os.environ["CARGO_TARGET_DIR"]) / "debug" / f"briareus-{provider}"
            expected = await reference(provider)
            with tempfile.TemporaryDirectory(prefix="briareus-runtime-") as mount:
                env = {
                    "PATH": os.environ["PATH"],
                    "HOME": os.environ["HOME"],
                    "BIND_HOST": "127.0.0.1",
                    "PORT": str(p),
                    "CONTROL_PANEL_URL": f"http://127.0.0.1:{panel.server_port}",
                    "BRIAREUS_SERVICE_TOKEN": "fixture-panel",
                    "SERVER_MOUNT_PATH": mount,
                    "DEPLOYMENT_ENVIRONMENT": "local",
                    "RUST_MCP_DISCOVERY_ENABLED": "false",
                    "OTEL_ENDPOINT": f"http://127.0.0.1:{panel.server_port}",
                    "OTEL_BEARER_TOKEN": "fixture-collector",
                    "OTEL_METRIC_EXPORT_INTERVAL_MS": "1000",
                }
                proc = await asyncio.create_subprocess_exec(
                    str(binary),
                    env=env,
                    stdout=asyncio.subprocess.PIPE,
                    stderr=asyncio.subprocess.PIPE,
                )
                processes.append(proc)
                url = f"http://127.0.0.1:{p}"
                for _ in range(100):
                    try:
                        assert await asyncio.to_thread(health_bytes, url + "/health") == b"ok"
                        break
                    except OSError:
                        if proc.returncode is not None:
                            raise RuntimeError(
                                f"{provider} process exited: {await proc.communicate()}"
                            ) from None
                        await asyncio.sleep(0.05)
                else:
                    raise RuntimeError(f"{provider} health timeout")
                health = json.loads(
                    await asyncio.to_thread(health_bytes, url + "/health/discovery")
                )
                assert health["service"]["id"] == provider and health["environment"] == "local"
                POLICY.update(
                    local_first_guidance=False,
                    local_git_transport_enabled=True,
                    remote_source_mutations_enabled=True,
                )
                async with Client(url + "/mcp") as c:
                    actual = await check_surface(c, provider, expected)
                    await check_policy(c, actual)
                proc.send_signal(signal.SIGINT)
                out, err = await asyncio.wait_for(proc.communicate(), timeout=10)
                assert proc.returncode == 0, (provider, out, err)
                if provider == "gitlab":
                    check_spans()
                print(
                    provider,
                    len(actual),
                    "tools + 4 resources + 2 templates + prompt; full metadata, "
                    "workflow bytes, Panel identity, dynamic policy and shutdown PASS",
                )
    finally:
        for proc in processes:
            if proc.returncode is None:
                proc.send_signal(signal.SIGINT)
                try:
                    await asyncio.wait_for(proc.communicate(), timeout=5)
                except TimeoutError:
                    proc.kill()
                    await proc.communicate()
        panel.shutdown()
        panel.server_close()
        thread.join()


if __name__ == "__main__":
    asyncio.run(main())
