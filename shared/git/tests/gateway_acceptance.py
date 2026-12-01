"""Local Gateway -> both Rust Hands -> real Panel SQLite acceptance.

External OIDC and provider HTTP are isolated fixtures. A real, isolated native
Valkey process serves the registry, account cache and Panel realtime bus.
No production credentials, endpoints, or services are used.
"""

from __future__ import annotations

import asyncio
import json
import os
import shutil
import socketserver
import subprocess
import tempfile
import threading
import time
import unittest
from collections.abc import AsyncIterator, Iterator
from contextlib import ExitStack, asynccontextmanager, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, ClassVar

import httpx
import valkey
from fastmcp import Client
from fastmcp.client.transports import StreamableHttpTransport
from runtime_acceptance import ROOT, reference, wire
from test_briareus_gateway_runtime import (
    SERVICE_TOKEN,
    GatewayRuntimeContracts,
    base_url,
    free_port,
    process,
)


@contextmanager
def native_valkey(port: int, root: Path) -> Iterator[valkey.Valkey]:
    binary = os.environ.get("BRIAREUS_TEST_VALKEY_BINARY") or shutil.which("valkey-server")
    if not binary:
        raise RuntimeError("Set BRIAREUS_TEST_VALKEY_BINARY to the native valkey-server executable")
    with tempfile.TemporaryFile() as log:
        child = subprocess.Popen(
            [
                binary,
                "--bind",
                "127.0.0.1",
                "--port",
                str(port),
                "--protected-mode",
                "yes",
                "--requirepass",
                "synthetic-cache-password",
                "--save",
                "",
                "--appendonly",
                "no",
                "--dir",
                str(root),
            ],
            env={"PATH": os.environ["PATH"], "HOME": str(root)},
            stdout=log,
            stderr=subprocess.STDOUT,
        )
        client = valkey.Valkey(
            host="127.0.0.1", port=port, password="synthetic-cache-password", socket_timeout=1
        )
        try:
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                if child.poll() is not None:
                    break
                try:
                    if client.ping():
                        break
                except valkey.exceptions.ConnectionError:
                    pass
                time.sleep(0.05)
            else:
                raise AssertionError("Valkey readiness timed out")
            if child.poll() is not None:
                log.seek(0)
                raise AssertionError(log.read().decode(errors="replace"))
            yield client
        finally:
            client.close()
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait(timeout=5)


class Provider(BaseHTTPRequestHandler):
    requests: ClassVar[list[tuple[str, str]]] = []

    def log_message(self, *_: object) -> None:
        pass

    def do_GET(self) -> None:
        path = self.path.split("?", 1)[0]
        if path == "/repos/team/repo/contents/fixture.txt":
            assert self.headers.get("Authorization") == "Bearer synthetic-github-token"
            body = {
                "type": "file",
                "encoding": "base64",
                "content": "aGVsbG8=",
                "size": 5,
                "path": "fixture.txt",
                "sha": "fixture-sha",
            }
            provider = "github"
        elif path == "/api/v4/projects/team%2Frepo":
            assert self.headers.get("PRIVATE-TOKEN") == "synthetic-gitlab-token"
            body = {"id": 7, "path_with_namespace": "team/repo", "visibility": "private"}
            provider = "gitlab"
        else:
            self.send_error(404)
            return
        self.requests.append((provider, path))
        data = json.dumps(body).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


@contextmanager
def running_server(server: socketserver.BaseServer) -> Iterator[None]:
    thread = threading.Thread(target=server.serve_forever)
    thread.start()
    try:
        yield
    finally:
        server.shutdown()
        server.server_close()
        thread.join()


class LegacyClient:
    """Explicit 2025-11-25 client for the current Gateway migration boundary."""

    def __init__(self, http: httpx.AsyncClient, path: str) -> None:
        self.http = http
        self.path = path
        self.request_id = 0

    async def request(self, method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        self.request_id += 1
        request = {"jsonrpc": "2.0", "id": self.request_id, "method": method}
        if params is not None:
            request["params"] = params
        response = await self.http.post(self.path, json=request)
        response.raise_for_status()
        session = response.headers.get("mcp-session-id")
        if session:
            self.http.headers["Mcp-Session-Id"] = session
        if response.headers.get("content-type", "").startswith("application/json"):
            payload = response.json()
        else:
            payload = next(
                json.loads(line[6:])
                for line in response.text.splitlines()
                if line.startswith("data: ") and line[6:].strip()
            )
        if "error" in payload:
            raise AssertionError(payload["error"])
        return payload["result"]

    async def list_tools(self) -> list[dict[str, Any]]:
        return (await self.request("tools/list"))["tools"]

    async def call_tool(self, name: str, arguments: dict[str, Any]) -> dict[str, Any]:
        return await self.request("tools/call", {"name": name, "arguments": arguments})


@asynccontextmanager
async def legacy_client(path: str, token: str) -> AsyncIterator[LegacyClient]:
    async with httpx.AsyncClient(
        trust_env=False,
        timeout=15,
        headers={
            "Authorization": "Bearer " + token,
            "Accept": "application/json, text/event-stream",
        },
    ) as http:
        client = LegacyClient(http, path)
        initialized = await client.request(
            "initialize",
            {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "source-control-legacy-acceptance", "version": "1"},
            },
        )
        assert initialized["protocolVersion"] == "2025-11-25"
        http.headers["MCP-Protocol-Version"] = "2025-11-25"
        try:
            reply = await http.post(
                path, json={"jsonrpc": "2.0", "method": "notifications/initialized"}
            )
            reply.raise_for_status()
            yield client
        finally:
            if "Mcp-Session-Id" in http.headers:
                reply = await http.delete(path)
                reply.raise_for_status()


class IntegratedAcceptance(GatewayRuntimeContracts):
    # Use the established real Gateway/API process and isolated OIDC fixture.
    def test_source_control(self) -> None:
        cache_port = free_port()
        cache_url = f"redis://127.0.0.1:{cache_port}/0"
        self.api_env["VALKEY_URL"] = cache_url
        lease_pattern = "briareus:runtime-test:services:test:lease:*"
        provider = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
        provider_url = base_url(provider.server_port)
        hand_ports = {p: free_port() for p in ("github", "gitlab")}
        public_url = base_url(self.gateway_port)
        self.gateway_env.update(
            {
                "VALKEY_URL": cache_url,
                "GATEWAY_TEST_TARGETS_JSON": json.dumps(
                    {p: base_url(port) for p, port in hand_ports.items()}
                ),
            }
        )
        token = self.provider.token()
        headers = {"Authorization": "Bearer " + token, "Origin": public_url}
        Provider.requests.clear()
        with (
            native_valkey(cache_port, self.root) as registry,
            running_server(provider),
            self.gateway(),
            ExitStack() as api_stack,
        ):
            api_stack.enter_context(self.api())
            with httpx.Client(
                base_url=public_url, headers=headers, trust_env=False, timeout=12
            ) as public:
                self.assert_identity(public, token)
                accounts = {}
                payloads = {}
                for p in hand_ports:
                    payload = {
                        "alias": "fixture-" + p,
                        "provider": p,
                        "auth_type": "github_token" if p == "github" else "private_token",
                        "credential": "synthetic-" + p + "-token",
                        "base_url": "https://api.github.com" if p == "github" else provider_url,
                    }
                    created = public.post("/api/accounts", json=payload)
                    self.assertEqual(created.status_code, 201, created.text)
                    self.assertNotIn(payload["credential"], created.text)
                    accounts[p] = created.json()["id"]
                    payloads[p] = payload
                with ExitStack() as hands:
                    for p, port in hand_ports.items():
                        env = {
                            **self.common,
                            "BIND_HOST": "127.0.0.1",
                            "PORT": str(port),
                            "CONTROL_PANEL_URL": base_url(self.api_port),
                            "RUST_MCP_DISCOVERY_ENABLED": "true",
                            "RUST_MCP_AUDIT_ENABLED": "true",
                            "VALKEY_URL": self.gateway_env["VALKEY_URL"],
                        }
                        if p == "github":
                            env["BRIAREUS_TEST_GITHUB_ORIGIN"] = provider_url
                        binary = Path(os.environ["CARGO_TARGET_DIR"]) / "debug" / f"briareus-{p}"
                        hands.enter_context(process([str(binary)], env, port))
                    leases = set(registry.scan_iter(match=lease_pattern))
                    self.assertEqual(len(leases), 2)
                    asyncio.run(self.exercise_hands(public_url, token, accounts))
                    self.assertEqual([p for p, _ in Provider.requests], ["github", "gitlab"])
                    # Confirm account revocation through the same still-running Hand.
                    disabled = public.put(
                        f"/api/accounts/gitlab/{accounts['gitlab']}",
                        json={**payloads["gitlab"], "enabled": False},
                    )
                    self.assertEqual(disabled.status_code, 200, disabled.text)
                    asyncio.run(self.reject_revoked(public_url, token, accounts["gitlab"]))
                    self.assertEqual(len(Provider.requests), 2)
                    # After eight seconds an unrenewed 20-second lease has <=12 seconds left.
                    time.sleep(8.1)
                    self.assertEqual(set(registry.scan_iter(match=lease_pattern)), leases)
                    self.assertTrue(all(registry.ttl(k) >= 14 for k in leases))
                # Process context sends SIGTERM; each Hand must withdraw its own lease.
                self.assertFalse(list(registry.scan_iter(match=lease_pattern)))
                with httpx.Client(
                    base_url=base_url(self.api_port),
                    trust_env=False,
                    headers={"Authorization": "Bearer " + SERVICE_TOKEN},
                ) as internal:
                    events = internal.get("/internal/events/recent").json()["events"]
                    for p, name in (("github", "get_file"), ("gitlab", "project_status")):
                        self.assertTrue(
                            any(
                                x["module"] == p and x["tool"] == name and x["status"] == "success"
                                for x in events
                            ),
                            events,
                        )
                    self.assertTrue(
                        any(
                            x["module"] == "gitlab"
                            and x["tool"] == "project_status"
                            and x["status"] == "error"
                            for x in events
                        )
                    )
                    self.assertNotIn("synthetic-github-token", json.dumps(events))
                    self.assertNotIn("synthetic-gitlab-token", json.dumps(events))
                    # Restart actual Panel against the original local database.
                    api_stack.close()
                    api_stack.enter_context(self.api())
                    self.assertEqual(
                        internal.get("/internal/events/recent").json()["count"], len(events)
                    )
                    self.assertEqual(
                        internal.get("/internal/accounts", params={"provider": "github"}).json()[
                            "accounts"
                        ][0]["id"],
                        accounts["github"],
                    )

    async def exercise_hands(self, public: str, token: str, accounts: dict[str, str]) -> None:
        async with httpx.AsyncClient(trust_env=False) as http:
            for p in accounts:
                response = await http.post(
                    f"{public}/svc/{p}/mcp",
                    json={"jsonrpc": "2.0", "id": 1, "method": "tools/list"},
                )
                self.assertEqual(response.status_code, 401)
        for p in accounts:
            expected = await reference(p)
            path = f"{public}/svc/{p}/mcp"
            if os.environ.get("BRIAREUS_TEST_GATEWAY_PROTOCOL") == "2025-11-25":
                async with legacy_client(path, token) as c:
                    actual = {t["name"] for t in await c.list_tools()}
                    baseline = json.loads(
                        (ROOT / f"services/hands/svc/{p}/tests/mcp_catalog.json").read_text()
                    )["tools"]
                    self.assertEqual(actual, {t["name"] for t in baseline + expected["tools"]})
                    if p == "github":
                        result = await c.call_tool(
                            "get_file",
                            {
                                "account_id": accounts[p],
                                "repository": "team/repo",
                                "path": "fixture.txt",
                            },
                        )
                        self.assertFalse(result.get("isError"), result)
                        self.assertEqual(result["structuredContent"]["content"], "hello")
                    else:
                        result = await c.call_tool(
                            "project_status",
                            {
                                "account_id": accounts[p],
                                "project": "team/repo",
                            },
                        )
                        self.assertFalse(result.get("isError"), result)
                        self.assertEqual(result["structuredContent"]["project"]["id"], 7)
                continue
            async with Client(
                StreamableHttpTransport(path, headers={"Authorization": "Bearer " + token})
            ) as c:
                actual = {t["name"]: t for t in wire(await c.list_tools())}
                baseline = json.loads(
                    (ROOT / f"services/hands/svc/{p}/tests/mcp_catalog.json").read_text()
                )["tools"]
                self.assertEqual(actual.keys(), {t["name"] for t in baseline + expected["tools"]})
                if p == "github":
                    result = await c.call_tool_mcp(
                        "get_file",
                        {
                            "account_id": accounts[p],
                            "repository": "team/repo",
                            "path": "fixture.txt",
                        },
                    )
                    self.assertFalse(result.is_error, result.content)
                    self.assertEqual(result.structured_content["content"], "hello")
                else:
                    result = await c.call_tool_mcp(
                        "project_status", {"account_id": accounts[p], "project": "team/repo"}
                    )
                    self.assertFalse(result.is_error, result.content)
                    self.assertEqual(result.structured_content["project"]["id"], 7)

    async def reject_revoked_modern(self, public: str, token: str, account_id: str) -> None:
        async with Client(
            StreamableHttpTransport(
                f"{public}/svc/gitlab/mcp", headers={"Authorization": "Bearer " + token}
            )
        ) as c:
            result = await c.call_tool_mcp(
                "project_status", {"account_id": account_id, "project": "team/repo"}
            )
            self.assertTrue(result.is_error)

    async def reject_revoked(self, public: str, token: str, account_id: str) -> None:
        if os.environ.get("BRIAREUS_TEST_GATEWAY_PROTOCOL") == "2025-11-25":
            async with legacy_client(f"{public}/svc/gitlab/mcp", token) as c:
                result = await c.call_tool(
                    "project_status",
                    {
                        "account_id": account_id,
                        "project": "team/repo",
                    },
                )
                self.assertTrue(result.get("isError"))
        else:
            await self.reject_revoked_modern(public, token, account_id)


if __name__ == "__main__":
    unittest.main(argv=[__file__, "IntegratedAcceptance.test_source_control", "-v"])
