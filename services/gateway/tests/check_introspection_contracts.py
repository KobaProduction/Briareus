"""RFC7662 opaque access-token authorization with private-key JWT client authentication."""

from __future__ import annotations

import asyncio
import sys
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "shared/python/environment-models/src"))
sys.path.insert(0, str(ROOT / "shared/python/environment-parsing/src"))
sys.path.insert(0, str(ROOT / "shared/contracts/json-values/src"))
sys.path.insert(0, str(ROOT / "shared/contracts/identity/src"))
sys.path.insert(0, str(Path(__file__).resolve().parent))
from check_mcp_sessions import provider_fixture  # noqa: E402
from check_oidc_contracts import MachineAssertionFixture, issuer_fixture, rust_gateway  # noqa: E402


class OpaqueTokenContract(unittest.IsolatedAsyncioTestCase):
    async def test_concurrent_cache_misses_share_one_introspection(self) -> None:
        replies: dict[str, dict[str, object]] = {}
        machine = MachineAssertionFixture()
        async with (
            issuer_fixture(replies, machine=machine, introspection_delay=0.2) as (issuer, _),
            provider_fixture("Introspection Concurrent") as (provider, _),
        ):
            now = int(time.time())
            replies["concurrent-token"] = {
                "active": True,
                "iss": issuer,
                "aud": "fixture-project",
                "sub": "fixture-user",
                "client_id": "fixture-client",
                "exp": now + 180,
                "iat": now - 5,
                "roles": ["tambov"],
            }
            async with rust_gateway(
                issuer,
                "list",
                '["roles"]',
                "",
                verification_mode="introspection",
                machine_credential=machine.credential,
                targets={"signoz": provider},
            ) as (client, endpoint):

                async def request(request_id: int) -> int:
                    result = await client.post(
                        endpoint,
                        headers={
                            "Authorization": "Bearer concurrent-token",
                            "Accept": "application/json, text/event-stream",
                        },
                        json={
                            "jsonrpc": "2.0",
                            "id": request_id,
                            "method": "initialize",
                            "params": {
                                "protocolVersion": "2025-03-26",
                                "capabilities": {},
                                "clientInfo": {"name": "fixture", "version": "1"},
                            },
                        },
                    )
                    return result.status_code

                started = time.monotonic()
                self.assertEqual(await asyncio.gather(*(request(i) for i in range(8))), [200] * 8)
                print(
                    f"cold concurrent introspection: {len(machine.assertions)} issuer requests, "
                    f"{(time.monotonic() - started) * 1000:.1f} ms for 8 callers",
                    flush=True,
                )
                self.assertEqual(len(machine.assertions), 1)
                self.assertEqual(await request(10), 200)
                self.assertEqual(len(machine.assertions), 1)

    async def test_introspection_issuer_audience_roles_and_expiration(self) -> None:
        replies: dict[str, dict[str, object]] = {}
        machine = MachineAssertionFixture()
        async with (
            issuer_fixture(replies, machine=machine) as (issuer, _),
            provider_fixture("Introspection Synthetic") as (provider, _),
        ):
            now = int(time.time())
            role_key = "urn:zitadel:iam:org:project:fixture-project:roles"
            for role_format, role_path, organization in (
                ("list", '["roles"]', ""),
                ("organization_grants", f'["{role_key}"]', "fixture-org"),
            ):
                valid_role: dict[str, object] = (
                    {"roles": ["tambov"]}
                    if role_format == "list"
                    else {role_key: {"tambov": {"fixture-org": "fixture-project"}}}
                )
                absent_role: dict[str, object] = (
                    {"roles": ["other-node"]}
                    if role_format == "list"
                    else {role_key: {"tambov": {"wrong-org": "fixture-project"}}}
                )
                base = {
                    "active": True,
                    "iss": issuer,
                    "aud": "fixture-project",
                    "sub": "fixture-user",
                    "client_id": "fixture-client",
                    "exp": now + 180,
                    "iat": now - 5,
                    **valid_role,
                }
                scenarios: dict[str, tuple[dict[str, object], bool]] = {
                    "valid": (base, True),
                    "wrong_audience": ({**base, "aud": "not-project"}, False),
                    "wrong_issuer": ({**base, "iss": "https://other.example"}, False),
                    "wrong_role": ({**base, **absent_role}, False),
                    "expired": ({**base, "exp": now - 5}, False),
                    "future_nbf": ({**base, "nbf": now + 60}, False),
                    "future_iat": ({**base, "iat": now + 60}, False),
                    "wrong_azp": ({**base, "azp": "another-client"}, False),
                    "no_client": ({k: v for k, v in base.items() if k != "client_id"}, False),
                    "inactive": ({"active": False}, False),
                }
                prefix = f"opaque-{role_format}-"
                replies.update({prefix + key: value for key, (value, _) in scenarios.items()})
                async with rust_gateway(
                    issuer,
                    role_format,
                    role_path,
                    organization,
                    verification_mode="introspection",
                    machine_credential=machine.credential,
                    targets={"signoz": provider},
                ) as (client, endpoint):
                    for name, (_, expected) in scenarios.items():
                        token = prefix + name
                        result = await client.post(
                            endpoint,
                            headers={
                                "Authorization": "Bearer " + token,
                                "Accept": "application/json, text/event-stream",
                            },
                            json={
                                "jsonrpc": "2.0",
                                "id": 1,
                                "method": "initialize",
                                "params": {
                                    "protocolVersion": "2025-03-26",
                                    "capabilities": {},
                                    "clientInfo": {"name": "fixture", "version": "1"},
                                },
                            },
                        )
                        with self.subTest(role_format=role_format, scenario=name):
                            self.assertEqual(
                                result.status_code == 200,
                                expected,
                                f"status={result.status_code} payload={result.text[:120]}",
                            )
                    token = prefix + "valid"
                    cached = await client.post(
                        endpoint,
                        headers={
                            "Authorization": "Bearer " + token,
                            "Accept": "application/json, text/event-stream",
                        },
                        json={
                            "jsonrpc": "2.0",
                            "id": 3,
                            "method": "initialize",
                            "params": {
                                "protocolVersion": "2025-03-26",
                                "capabilities": {},
                                "clientInfo": {"name": "fixture", "version": "1"},
                            },
                        },
                    )
                    self.assertEqual(cached.status_code, 200)
            self.assertEqual(len(machine.assertions), 20)


if __name__ == "__main__":
    unittest.main()
