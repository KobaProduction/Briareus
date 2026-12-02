"""Compare direct Hand replies with transparent HTTP Gateway replies."""

from __future__ import annotations

import time
import unittest

import httpx
import jwt
from check_mcp_sessions import provider_fixture, rpc
from check_oidc_contracts import issuer_fixture, rust_gateway


async def initialized_client(
    client: httpx.AsyncClient, path: str, token: str | None, protocol: str = "2025-03-26"
) -> dict[str, str]:
    headers = {
        "Accept": "application/json, text/event-stream",
        "Content-Type": "application/json",
    }
    if token is not None:
        headers["Authorization"] = "Bearer " + token
    initialized = await client.post(
        path,
        headers=headers,
        json={
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": protocol,
                "capabilities": {},
                "clientInfo": {"name": "gateway-relay-contract", "version": "1"},
            },
        },
    )
    if initialized.status_code != 200:
        raise AssertionError(f"Initialize failed status={initialized.status_code}")
    if "result" not in rpc(initialized):
        raise AssertionError("Initialize has no MCP result")
    headers["MCP-Protocol-Version"] = rpc(initialized)["result"]["protocolVersion"]
    if session := initialized.headers.get("mcp-session-id"):
        headers["Mcp-Session-Id"] = session
    await client.post(
        path,
        headers=headers,
        json={
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        },
    )
    return headers


class McpRelayContracts(unittest.IsolatedAsyncioTestCase):
    async def test_tool_schemas_resources_and_results(self) -> None:
        async with (
            issuer_fixture() as (issuer, pem),
            provider_fixture("GitHub Synthetic") as (github, _),
            provider_fixture("SigNoz Synthetic") as (signoz, _),
            rust_gateway(
                issuer, "list", '["roles"]', "", targets={"github": github, "signoz": signoz}
            ) as (rust, rust_root),
            httpx.AsyncClient(trust_env=False, timeout=20) as direct,
        ):
            now = int(time.time())
            bearer = jwt.encode(
                {
                    "iss": issuer,
                    "aud": "fixture-project",
                    "sub": "fixture-user",
                    "client_id": "fixture-client",
                    "exp": now + 240,
                    "iat": now - 10,
                    "roles": ["tambov"],
                },
                pem,
                algorithm="RS256",
                headers={"kid": "fixture-key-1"},
            )
            for origin, route in (
                (github, "/svc/github/mcp"),
                (signoz, "/observability/signoz/mcp"),
            ):
                upstream = origin + "/mcp"
                relayed = rust_root.replace("/observability/signoz/mcp", route)
                for protocol in ("2025-03-26", "2025-11-25"):
                    hd = await initialized_client(direct, upstream, None, protocol)
                    hr = await initialized_client(rust, relayed, bearer, protocol)
                    self.assertEqual(hd["MCP-Protocol-Version"], hr["MCP-Protocol-Version"])
                    for i, (method, params) in enumerate(
                        (
                            ("tools/list", {}),
                            ("tools/call", {"name": "identify_fixture", "arguments": {}}),
                            (
                                "tools/call",
                                {"name": "add_numbers", "arguments": {"left": 4, "right": 7}},
                            ),
                            ("resources/list", {}),
                            ("resources/read", {"uri": "fixture://marker"}),
                            ("prompts/list", {}),
                            ("prompts/get", {"name": "fixture_prompt", "arguments": {}}),
                        )
                    ):
                        message = {
                            "jsonrpc": "2.0",
                            "id": 100 + i,
                            "method": method,
                            "params": params,
                        }
                        expected = await direct.post(upstream, headers=hd, json=message)
                        actual = await rust.post(relayed, headers=hr, json=message)
                        with self.subTest(route=route, protocol=protocol, method=method):
                            self.assertEqual(actual.status_code, expected.status_code)
                            self.assertEqual(rpc(actual), rpc(expected))
                    message = {"jsonrpc": "2.0", "id": 750, "method": "tools/list", "params": {}}
                    for extra, status in (
                        ({"Host": "untrusted.example"}, 421),
                        ({"Origin": "https://untrusted.example"}, 403),
                        ({"Origin": "https://briareus.example"}, 200),
                    ):
                        self.assertEqual(
                            (
                                await rust.post(relayed, headers={**hr, **extra}, json=message)
                            ).status_code,
                            status,
                        )
                    self.assertEqual(
                        (await rust.delete(relayed, headers=hr)).status_code,
                        (await direct.delete(upstream, headers=hd)).status_code,
                    )
                    self.assertEqual(
                        (await rust.post(relayed, headers=hr, json=message)).status_code, 404
                    )


if __name__ == "__main__":
    unittest.main()
