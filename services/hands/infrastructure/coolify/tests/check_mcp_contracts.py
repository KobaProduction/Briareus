"""Native Coolify MCP contract acceptance against isolated synthetic HTTP providers."""

from __future__ import annotations

import asyncio
import json
import os
import socket
import subprocess
import threading
import time
import unittest
from collections.abc import Callable, Coroutine
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.parse import parse_qs, urlsplit

import httpx
from fastmcp import Client
from fastmcp.skills import SkillsClientExtension

OWNER = Path(__file__).resolve().parents[1]
BINARY = Path(
    os.environ.get("BRIAREUS_TEST_COOLIFY_BINARY", OWNER / "target/debug/briareus-coolify")
)
PROVIDER_TOKEN = "synthetic-provider-token"
PANEL_TOKEN = "synthetic-panel-token"
FIXTURE_VALUE = "synthetic-local-value"
ROWS = [
    {"key": "LOCAL", "value": FIXTURE_VALUE, "is_shared": False},
    {"key": "LOCKED", "real_value": "synthetic-locked-value", "is_locked": True},
    {"key": "SHARED", "value": "synthetic-shared-value", "is_shared": True},
    {"key": "REFERENCE", "value": "{{project.X}}", "real_value": "synthetic-reference-value"},
    {"key": "REDACTED", "value": "********"},
    {"key": "SHORT", "value": "abcd"},
    {"key": "EMPTY", "value": ""},
]


class Fixture:
    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.requests: list[tuple[str, str, str]] = []
        self.audit: list[object] = []
        self.audit_received = threading.Event()
        self.status = 200
        self.revision = "r1"
        self.enabled = True
        self.env_rows = ROWS.copy()
        self.provider = self.server("provider")
        self.panel = self.server("panel")
        for server in (self.provider, self.panel):
            threading.Thread(target=server.serve_forever, daemon=True).start()

    def server(self, role: str) -> ThreadingHTTPServer:
        fixture = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, _format: str, *_args: object) -> None:
                pass

            def respond(self, value: object, status: int = 200) -> None:
                data = json.dumps(value).encode() if status != 204 else b""
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def handle_request(self) -> None:
                token = PANEL_TOKEN if role == "panel" else PROVIDER_TOKEN
                if self.headers.get("Authorization") != "Bearer " + token:
                    self.respond({}, 401)
                    return
                with fixture.lock:
                    fixture.requests.append((role, self.command, self.path))
                path = urlsplit(self.path).path
                if role == "panel":
                    account = {
                        "id": "test-id",
                        "alias": "fixture",
                        "provider": "coolify",
                        "auth_type": "coolify_api_token",
                        "credential": PROVIDER_TOKEN,
                        "base_url": f"http://127.0.0.1:{fixture.provider.server_port}",
                        "enabled": fixture.enabled,
                        "verify_tls": True,
                        "ca_cert_pem": None,
                        "created_at": "created",
                        "updated_at": fixture.revision,
                        "external_id": None,
                    }
                    if path == "/internal/accounts":
                        self.respond({"accounts": [account], "count": 1})
                    elif path == "/internal/accounts/test-id/resolve":
                        self.respond(account)
                    elif path == "/internal/events/batch":
                        data = json.loads(
                            self.rfile.read(int(self.headers.get("Content-Length", "0")))
                        )
                        with fixture.lock:
                            fixture.audit.append(data)
                            fixture.audit_received.set()
                        self.respond({}, 204)
                    else:
                        self.respond({}, 404)
                    return
                if fixture.status != 200:
                    self.respond({"secret": "synthetic-error-body"}, fixture.status)
                    return
                if path == "/api/v1/deploy":
                    query = parse_qs(urlsplit(self.path).query)
                    self.respond(
                        {
                            "deployments": [
                                {
                                    "resource_uuid": query["uuid"][0],
                                    "deployment_uuid": "d",
                                    "secret": "omit-me",
                                }
                            ]
                        }
                    )
                elif path.endswith("/restart"):
                    self.respond({"message": "queued", "deployment_uuid": "d", "secret": "omit-me"})
                elif path.endswith("/envs"):
                    self.respond(fixture.env_rows)
                elif path.endswith("/storages"):
                    self.respond(
                        {
                            "persistent_storages": [
                                {"name": "data", "mount_path": "/data", "host_path": "omit-me"}
                            ],
                            "file_storages": [{"name": "cfg", "content": "omit-me"}],
                        }
                    )
                elif path.endswith("/logs") or (
                    path.startswith("/api/v1/deployments/")
                    and not path.startswith("/api/v1/deployments/applications/")
                ):
                    self.respond(
                        {
                            "status": "finished",
                            "deployment_uuid": "d",
                            "logs": [
                                {
                                    "timestamp": "now",
                                    "type": "stdout",
                                    "output": (
                                        'API_TOKEN="secret with spaces"\n'
                                        "Authorization: Bearer synthetic-log-key\n"
                                        f"{PROVIDER_TOKEN}\n\u043e\u0448\u0438\u0431\u043a\u0430 🚀"
                                    ),
                                    "command": "omit-me",
                                }
                            ],
                        }
                    )
                elif path.startswith("/api/v1/deployments/applications/"):
                    self.respond({"deployments": [{"status": "finished", "secret": "omit-me"}]})
                elif path == "/api/v1/services/svc":
                    self.respond(
                        {
                            "name": "service",
                            "docker_compose": "omit-me",
                            "applications": [{"name": "web", "secret": "omit-me"}],
                            "databases": [{"name": "db", "password": "omit-me"}],
                        }
                    )
                elif path in (
                    "/api/v1/servers",
                    "/api/v1/servers/s/resources",
                    "/api/v1/applications",
                    "/api/v1/services",
                    "/api/v1/deployments",
                ):
                    self.respond(
                        [
                            {
                                "uuid": "id",
                                "name": "fixture",
                                "status": "healthy",
                                "secret": "omit-me",
                            }
                        ]
                    )
                elif path in ("/api/v1/teams/current", "/api/v1/applications/app"):
                    self.respond({"uuid": "app", "name": "fixture", "secret": "omit-me"})
                else:
                    self.respond({}, 404)

            do_GET = handle_request
            do_POST = handle_request

        return ThreadingHTTPServer(("127.0.0.1", 0), Handler)

    def close(self) -> None:
        for server in (self.provider, self.panel):
            server.shutdown()
            server.server_close()

    def provider_count(self) -> int:
        with self.lock:
            return sum(role == "provider" for role, _, _ in self.requests)


def spare_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


class CoolifyContracts(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        if not BINARY.is_file():
            raise RuntimeError("Build native Coolify binary before acceptance")
        cls.fixture = Fixture()
        cls.port = spare_port()
        cls.url = f"http://127.0.0.1:{cls.port}"
        env = {
            **os.environ,
            "CONTROL_PANEL_URL": f"http://127.0.0.1:{cls.fixture.panel.server_port}",
            "BRIAREUS_SERVICE_TOKEN": PANEL_TOKEN,
            "PORT": str(cls.port),
            "BIND_HOST": "127.0.0.1",
            "PRIVATE_MCP_ALLOWED_HOSTS": "127.0.0.1:*",
            "RUST_MCP_DISCOVERY_ENABLED": "false",
            "RUST_MCP_AUDIT_ENABLED": "true",
            "RUST_MCP_AUDIT_QUEUE_ENTRIES": "256",
            "OTEL_ENDPOINT": "",
            "DEPLOYMENT_ENVIRONMENT": "test",
            "SOURCE_COMMIT": "abcdef1234567890",
        }
        cls.process = subprocess.Popen(
            [str(BINARY)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE
        )
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if cls.process.poll() is not None:
                break
            try:
                if httpx.get(cls.url + "/health", timeout=1).status_code == 200:
                    return
            except httpx.HTTPError:
                time.sleep(0.1)
        cls.tearDownClass()
        raise RuntimeError("Native Coolify failed to start")

    @classmethod
    def tearDownClass(cls) -> None:
        cls.process.terminate()
        try:
            cls.process.wait(10)
        except subprocess.TimeoutExpired:
            cls.process.kill()
            cls.process.wait()
        if cls.process.stderr:
            cls.process.stderr.close()
        cls.fixture.close()

    def run_async(self, scenario: Callable[[], Coroutine[Any, Any, None]]) -> None:
        asyncio.run(scenario())

    def test_wire_catalog_and_workflow(self) -> None:
        async def scenario() -> None:
            async with Client(self.url + "/mcp", extensions=[SkillsClientExtension()]) as client:
                tools = [
                    t.model_dump(mode="json", by_alias=True, exclude_none=True)
                    for t in await client.list_tools()
                ]
                expected = json.loads((OWNER / "src/tools.json").read_text())
                self.assertEqual(tools, expected)
                for method, name in (
                    ("list_resources", "resources.json"),
                    ("list_resource_templates", "resource_templates.json"),
                    ("list_prompts", "prompts.json"),
                ):
                    actual = [
                        v.model_dump(mode="json", by_alias=True, exclude_none=True)
                        for v in await getattr(client, method)()
                    ]
                    self.assertEqual(actual, json.loads((OWNER / "src" / name).read_text()))
                expected_skill = json.loads((OWNER / "src/skill.json").read_text())
                skills = await client.list_skills()
                self.assertEqual(len(skills), 1)
                self.assertEqual(
                    skills[0].model_dump(mode="json", by_alias=True, exclude_none=True),
                    expected_skill,
                )
                loaded = await client.get_skill(skills[0].uri)
                self.assertEqual(
                    loaded.model_dump(mode="json", by_alias=True, exclude_none=True), expected_skill
                )
                skill = (OWNER / "src/skills/coolify-deployment-workflow/SKILL.md").read_text()
                result = await client.call_tool("read_project_workflow", {})
                self.assertEqual(result.content[0].text, skill)
                self.assertEqual(result.structured_content, {"result": skill})
                resource = await client.read_resource(
                    "skill://coolify-deployment-workflow/SKILL.md"
                )
                self.assertEqual(resource[0].text, skill)
                self.assertIn(
                    skill,
                    str((await client.get_prompt("project_workflow")).messages[0].content.text),
                )

        self.run_async(scenario)

    def test_safe_metadata_and_all_routes(self) -> None:
        async def scenario() -> None:
            async with Client(self.url + "/mcp") as client:
                base = {"account_id": "test-id"}
                operations = {
                    "sources": {},
                    "connection": base,
                    "current_team": base,
                    "list_servers": base,
                    "server_resources": {**base, "server_uuid": "s"},
                    "list_applications": base,
                    "list_services": base,
                    "get_service": {**base, "service_uuid": "svc"},
                    "get_application": {**base, "uuid": "app"},
                    "application_storages": {**base, "application_uuid": "app"},
                    "application_variables": {**base, "application_uuid": "app"},
                    "shared_variables": {
                        **base,
                        "scope": "project",
                        "project_uuid": "p",
                        "mode": "masked",
                    },
                    "list_deployments": base,
                    "list_application_deployments": {**base, "application_uuid": "app"},
                    "get_deployment": {**base, "uuid": "d"},
                    "get_deployment_logs": {**base, "uuid": "d"},
                    "get_application_logs": {
                        **base,
                        "application_uuid": "app",
                        "service_name": "web",
                    },
                    "get_service_logs": {**base, "service_uuid": "svc", "sub_service_name": "web"},
                }
                for name, args in operations.items():
                    with self.subTest(tool=name):
                        result = await client.call_tool("coolify_" + name, args)
                        self.assertFalse(result.is_error)
                        data = json.dumps(result.structured_content, ensure_ascii=False)
                        for secret in (
                            "omit-me",
                            PROVIDER_TOKEN,
                            FIXTURE_VALUE,
                            "secret with spaces",
                            "synthetic-log-key",
                            "synthetic-locked-value",
                        ):
                            self.assertNotIn(secret, data)
                for scope, args in (
                    ("team", {}),
                    ("environment", {"project_uuid": "p", "environment_uuid": "e"}),
                    ("server", {"server_uuid": "s"}),
                ):
                    await client.call_tool(
                        "coolify_shared_variables", {**base, "scope": scope, **args}
                    )
                for kind, field in (
                    ("application", "application_uuid"),
                    ("service", "service_uuid"),
                ):
                    for action in ("restart", "deploy"):
                        before = self.fixture.provider_count()
                        denied = await client.call_tool(
                            "coolify_" + action + "_" + kind,
                            {**base, field: "app"},
                            raise_on_error=False,
                        )
                        self.assertTrue(denied.is_error)
                        self.assertEqual(self.fixture.provider_count(), before)
                        result = await client.call_tool(
                            "coolify_" + action + "_" + kind,
                            {**base, field: "app", "confirm": True},
                        )
                        self.assertEqual(result.structured_content["state"], "submitted")
                        self.assertEqual(self.fixture.provider_count(), before + 1)

        self.run_async(scenario)

    def test_confirmation_scope_replay_and_provider_errors(self) -> None:
        async def scenario() -> None:
            async with Client(self.url + "/mcp") as client:
                base = {"account_id": "test-id", "application_uuid": "app"}
                prep = "coolify_prepare_application_variable_read"
                confirm = "coolify_confirm_application_variable_read"
                for key in ("LOCKED", "SHARED", "REFERENCE", "REDACTED"):
                    self.assertTrue(
                        (
                            await client.call_tool(prep, {**base, "key": key}, raise_on_error=False)
                        ).is_error
                    )
                staged = await client.call_tool(prep, {**base, "key": "LOCAL"})
                token = staged.structured_content["confirmation_token"]
                self.assertNotIn(FIXTURE_VALUE, json.dumps(staged.structured_content))
                args = {
                    **base,
                    "key": "LOCAL",
                    "confirmation_token": token,
                    "permission_confirmed": True,
                    "purpose": "Synthetic isolated test approval",
                }
                self.assertTrue(
                    (
                        await client.call_tool(
                            confirm, {**args, "permission_confirmed": False}, raise_on_error=False
                        )
                    ).is_error
                )
                self.assertTrue(
                    (
                        await client.call_tool(
                            confirm, {**args, "application_uuid": "other"}, raise_on_error=False
                        )
                    ).is_error
                )
                self.assertTrue(
                    (await client.call_tool(confirm, args, raise_on_error=False)).is_error
                )
                staged = await client.call_tool(prep, {**base, "key": "LOCAL"})
                args["confirmation_token"] = staged.structured_content["confirmation_token"]
                result = await client.call_tool(confirm, args)
                self.assertEqual(result.structured_content["value"], FIXTURE_VALUE)
                self.assertTrue(
                    (await client.call_tool(confirm, args, raise_on_error=False)).is_error
                )
                # Revalidate provider state after issuance, and deny stale account revisions.
                for rotate in (False, True):
                    staged = await client.call_tool(prep, {**base, "key": "LOCAL"})
                    args["confirmation_token"] = staged.structured_content["confirmation_token"]
                    if rotate:
                        self.fixture.revision = "r2"
                    else:
                        self.fixture.env_rows = [
                            {"key": "LOCAL", "value": FIXTURE_VALUE, "is_locked": True}
                        ]
                    try:
                        self.assertTrue(
                            (await client.call_tool(confirm, args, raise_on_error=False)).is_error
                        )
                    finally:
                        self.fixture.env_rows = ROWS.copy()
                        self.fixture.revision = "r1"
                for name, arguments, permission in (
                    ("get_application", {"account_id": "test-id", "uuid": "app"}, "read"),
                    ("get_application_logs", base, "read:sensitive"),
                    ("deploy_application", {**base, "confirm": True}, "deploy"),
                ):
                    self.fixture.status = 403
                    try:
                        reply = await client.call_tool(
                            "coolify_" + name, arguments, raise_on_error=False
                        )
                        self.assertTrue(reply.is_error)
                        self.assertIn(f"'{permission}'", reply.content[0].text)
                        self.assertNotIn("synthetic-error-body", reply.content[0].text)
                    finally:
                        self.fixture.status = 200
                for status in (401, 404, 500):
                    self.fixture.status = status
                    try:
                        reply = await client.call_tool(
                            "coolify_get_application",
                            {"account_id": "test-id", "uuid": "app"},
                            raise_on_error=False,
                        )
                        self.assertTrue(reply.is_error)
                        self.assertIn(str(status), reply.content[0].text)
                    finally:
                        self.fixture.status = 200
                before = self.fixture.provider_count()
                for name, arguments in (
                    ("get_application_logs", {**base, "lines": 0}),
                    ("get_application_logs", {**base, "offset": -1}),
                    (
                        "deploy_application",
                        {**base, "confirm": True, "application_uuid": "app,other"},
                    ),
                    ("deploy_application", {**base, "confirm": True, "unexpected": True}),
                    (
                        "shared_variables",
                        {"account_id": "test-id", "scope": "team", "project_uuid": "p"},
                    ),
                    ("get_application", {"account_id": "test-id", "uuid": ".."}),
                ):
                    self.assertTrue(
                        (
                            await client.call_tool(
                                "coolify_" + name, arguments, raise_on_error=False
                            )
                        ).is_error
                    )
                self.assertEqual(self.fixture.provider_count(), before)
                self.fixture.enabled = False
                try:
                    self.assertTrue(
                        (
                            await client.call_tool(
                                "coolify_application_variables", base, raise_on_error=False
                            )
                        ).is_error
                    )
                finally:
                    self.fixture.enabled = True
                self.assertEqual(self.fixture.provider_count(), before)
                await asyncio.to_thread(self.fixture.audit_received.wait, 3)
                self.assertTrue(self.fixture.audit)
                audit = json.dumps(self.fixture.audit)
                for secret in (
                    FIXTURE_VALUE,
                    token,
                    PROVIDER_TOKEN,
                    PANEL_TOKEN,
                    "Synthetic isolated test approval",
                    "synthetic-log-key",
                ):
                    self.assertNotIn(secret, audit)

        self.run_async(scenario)


if __name__ == "__main__":
    unittest.main()
