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


class NativeHandRelay(unittest.IsolatedAsyncioTestCase):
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
