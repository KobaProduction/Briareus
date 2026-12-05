"""Regression for MCP resultType loss: real GitLab Hand, modern wire protocol."""

from __future__ import annotations

import asyncio
import os
import tempfile
import unittest
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from pathlib import Path

import httpx
from check_concurrent_mcp_sessions import signed_token
from check_oidc_contracts import ROOT, free_port, issuer_fixture, rust_gateway
from fastmcp import Client
from fastmcp.client.transports import StreamableHttpTransport


@asynccontextmanager
async def gitlab_hand() -> AsyncIterator[str]:
    binary = Path(
        os.environ.get(
            "BRIAREUS_TEST_GITLAB_BINARY",
            str(ROOT / "services/hands/svc/gitlab/target/debug/briareus-gitlab"),
        )
    )
    port = free_port()
    origin = f"http://127.0.0.1:{port}"
    with tempfile.TemporaryDirectory(prefix="gateway-native-hand-") as workspace:
        proc = await asyncio.create_subprocess_exec(
            str(binary),
            "--local",
            env={
                "BIND_HOST": "127.0.0.1",
                "PORT": str(port),
                "CONTROL_PANEL_URL": "http://127.0.0.1:1",
                "BRIAREUS_SERVICE_TOKEN": "fixture",
                "RUST_MCP_DISCOVERY_ENABLED": "false",
                "RUST_MCP_AUDIT_ENABLED": "false",
                "WORKSPACE_ROOT": workspace,
            },
            stdout=asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.DEVNULL,
        )
        try:
            async with httpx.AsyncClient(trust_env=False, timeout=1) as client:
                for _ in range(150):
                    try:
                        if (await client.get(origin + "/health")).status_code == 200:
                            break
                    except httpx.HTTPError:
                        pass
                    if proc.returncode is not None:
                        raise RuntimeError("GitLab fixture exited before readiness")
                    await asyncio.sleep(0.025)
                else:
                    raise RuntimeError("GitLab fixture did not become ready")
            yield origin
        finally:
            if proc.returncode is None:
                proc.terminate()
            try:
                await asyncio.wait_for(proc.wait(), 6)
            except TimeoutError:
                proc.kill()
                await proc.wait()


@asynccontextmanager
async def server_hand() -> AsyncIterator[str]:
    binary = ROOT / "services/hands/server/target/debug/briareus-server"
    port = free_port()
    origin = f"http://127.0.0.1:{port}"
    with tempfile.TemporaryDirectory(prefix="gateway-server-hand-") as directory:
        proc = await asyncio.create_subprocess_exec(
            str(binary),
            env={
                "PATH": os.environ["PATH"],
                "BIND_HOST": "127.0.0.1",
                "PORT": str(port),
                "SERVER_MOUNT_PATH": directory + "/workspace",
                "TERMINAL_HOME": directory + "/home",
                "TERMINAL_CACHE_ROOT": directory + "/cache",
                "CONTROL_PANEL_URL": "http://127.0.0.1:1",
                "BRIAREUS_SERVICE_TOKEN": "fixture",
                "RUST_MCP_DISCOVERY_ENABLED": "false",
                "RUST_MCP_AUDIT_ENABLED": "false",
                "DEPLOYMENT_ENVIRONMENT": "fixture",
            },
            stdout=asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.DEVNULL,
        )
        try:
            async with httpx.AsyncClient(trust_env=False, timeout=1) as client:
                for _ in range(150):
                    try:
                        if (await client.get(origin + "/health")).status_code == 200:
                            break
                    except httpx.HTTPError:
                        pass
                    if proc.returncode is not None:
                        raise RuntimeError("Server fixture exited before readiness")
                    await asyncio.sleep(0.025)
                else:
                    raise RuntimeError("Server fixture did not become ready")
                health = (await client.get(origin + "/health/discovery")).json()
                assert health["service"] == {
                    "id": "server",
                    "name": "Server",
                    "group": "infrastructure",
                }
            yield origin
        finally:
            if proc.returncode is None:
                proc.terminate()
            try:
                await asyncio.wait_for(proc.wait(), 6)
            except TimeoutError:
                proc.kill()
                await proc.wait()


class NativeHandRelay(unittest.IsolatedAsyncioTestCase):
    async def test_server_infrastructure_route_preserves_authenticated_mcp(self) -> None:
        async with (
            issuer_fixture() as (issuer, key),
            server_hand() as upstream,
            rust_gateway(
                issuer,
                "list",
                '["roles"]',
                "",
                targets={"server": upstream},
                panel_url="http://127.0.0.1:1",
                identity_contract=True,
            ) as (
                http,
                endpoint,
            ),
        ):
            token = signed_token(issuer, key)
            base = endpoint.removesuffix("/observability/signoz/mcp")
            path = base + "/infrastructure/server/mcp"
            headers = {"Authorization": "Bearer " + token, "Host": "briareus.example"}
            self.assertEqual(
                (await http.post(base + "/server/mcp", headers=headers)).status_code, 404
            )
            self.assertEqual((await http.post(path)).status_code, 401)
            async with Client(upstream + "/mcp", timeout=10) as direct:
                expected = await direct.list_tools()
            async with Client(StreamableHttpTransport(path, headers=headers), timeout=10) as relay:
                self.assertEqual(await relay.list_tools(), expected)
                self.assertEqual(len(expected), 29)
                created = await relay.call_tool("workspace_create", {"workspace_id": "relay"})
                self.assertTrue(created.structured_content["created"])
                result = await relay.call_tool(
                    "terminal_exec",
                    {
                        "workspace_id": "relay",
                        "command": "printf server-relay-ok",
                    },
                )
                self.assertEqual(result.structured_content["stdout"], "server-relay-ok")
                self.assertEqual(result.structured_content["exit_code"], 0)
                await relay.call_tool("workspace_delete", {"workspace_id": "relay"})

    async def test_server_job_survives_gateway_restart_and_new_mcp_session(self) -> None:
        # Keep the actual Server process and its job alive while the public
        # Gateway and MCP client sessions are destroyed and recreated.
        async with issuer_fixture() as (issuer, key), server_hand() as upstream:
            headers = {
                "Authorization": "Bearer " + signed_token(issuer, key),
                "Host": "briareus.example",
            }
            async with rust_gateway(
                issuer, "list", '["roles"]', "", targets={"server": upstream}
            ) as (_, endpoint):
                path = endpoint.replace("/observability/signoz/mcp", "/infrastructure/server/mcp")
                async with Client(
                    StreamableHttpTransport(path, headers=headers), timeout=10
                ) as relay:
                    await relay.call_tool("workspace_create", {"workspace_id": "relay"})
                    started = await relay.call_tool(
                        "job_start",
                        {
                            "workspace_id": "relay",
                            "command": (
                                "stty -echo; printf READY; read -r line; "
                                "printf 'AFTER:%s' \"$line\""
                            ),
                            "interactive": True,
                        },
                    )
                    job_id = started.structured_content["job_id"]
                    first = await relay.call_tool("job_read", {"job_id": job_id, "wait_seconds": 5})
                    self.assertEqual(first.structured_content["output"], "READY")
                    cursor = first.structured_content["next_cursor"]
                    self.assertEqual(first.structured_content["state"], "running")
            async with rust_gateway(
                issuer, "list", '["roles"]', "", targets={"server": upstream}
            ) as (_, endpoint):
                path = endpoint.replace("/observability/signoz/mcp", "/infrastructure/server/mcp")
                async with Client(
                    StreamableHttpTransport(path, headers=headers), timeout=10
                ) as relay:
                    status = await relay.call_tool("job_status", {"job_id": job_id})
                    self.assertEqual(status.structured_content["state"], "running")
                    self.assertEqual(status.structured_content["output_bytes"], cursor)
                    await relay.call_tool("job_write", {"job_id": job_id, "data": "reconnected\n"})
                    completed = await relay.call_tool(
                        "job_wait", {"job_id": job_id, "timeout_seconds": 5}
                    )
                    self.assertEqual(completed.structured_content["exit_code"], 0)
                    self.assertEqual(completed.structured_content["state"], "completed")
                    tail = await relay.call_tool("job_read", {"job_id": job_id, "cursor": cursor})
                    self.assertEqual(tail.structured_content["output"], "AFTER:reconnected")
                    self.assertTrue(tail.structured_content["eof"])
                    self.assertFalse(tail.structured_content["output_truncated"])
                    await relay.call_tool("workspace_delete", {"workspace_id": "relay"})

    async def test_modern_protocol_preserves_native_tool_catalog_and_call(self) -> None:
        async with (
            issuer_fixture() as (issuer, key),
            gitlab_hand() as upstream,
            rust_gateway(issuer, "list", '["roles"]', "", targets={"gitlab": upstream}) as (
                _,
                endpoint,
            ),
        ):
            token = signed_token(issuer, key)
            path = endpoint.replace("/observability/signoz/mcp", "/svc/gitlab/mcp")
            async with Client(
                StreamableHttpTransport(upstream + "/mcp"),
                timeout=10,
            ) as direct:
                self.assertEqual(direct.protocol_version, "2026-07-28")
                expected = await direct.list_tools()
                expected_result = await direct.call_tool("read_project_workflow", {})
            async with Client(
                StreamableHttpTransport(
                    path,
                    headers={
                        "Authorization": "Bearer " + token,
                        "Host": "briareus.example",
                    },
                ),
                timeout=10,
            ) as relay:
                self.assertEqual(relay.protocol_version, "2026-07-28")
                actual = await relay.list_tools()
                actual_result = await relay.call_tool("read_project_workflow", {})
            self.assertTrue(expected)
            self.assertEqual(actual, expected)
            self.assertIn("project_status", {tool.name for tool in actual})
            self.assertFalse(expected_result.is_error)
            self.assertFalse(actual_result.is_error)
            self.assertTrue(expected_result.content)
            self.assertEqual(actual_result.content, expected_result.content)
            self.assertEqual(actual_result.structured_content, expected_result.structured_content)


if __name__ == "__main__":
    unittest.main()
