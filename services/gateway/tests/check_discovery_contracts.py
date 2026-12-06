"""Gateway discovery contracts against a synthetic Valkey."""

from __future__ import annotations

import asyncio
import json
import os
import socket
import sys
import time
import unittest
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from pathlib import Path

import httpx
import uvicorn
from check_telemetry import AUTH, Collector, collector, log_entries, trace_entries
from fixture_server import FixtureServer
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse
from starlette.routing import Route

ROOT = Path(__file__).resolve().parents[3]
for directory in (
    "shared/services/catalog/src",
    "shared/services/discovery/src",
    "shared/cache/src",
    "shared/python/environment-models/src",
    "shared/python/environment-parsing/src",
):
    sys.path.insert(0, str(ROOT / directory))

from briareus_service_catalog import ServiceDefinition  # noqa: E402

BINARY = Path(
    os.environ.get(
        "BRIAREUS_TEST_GATEWAY_BINARY", str(ROOT / "services/gateway/target/debug/briareus-gateway")
    )
)

GITHUB = ServiceDefinition(id="github", name="GitHub", group="svc")
SERVER = ServiceDefinition(id="server", name="Server", group="infrastructure")
CUSTOM = ServiceDefinition(id="custom-provider", name="Custom Provider", group="plugins")
RETIRED = ServiceDefinition(id="analysis", name="Analyzer-R", group="analysis")
STALE_SKILLS = ServiceDefinition(id="skills-manager", name="Skills Manager", group="development")
KNOWLEDGE = ServiceDefinition(id="skills-manager", name="Skills Manager", group="knowledge")


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


async def redis_connection(reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
    try:
        while not reader.at_eof():
            line = await reader.readline()
            if not line:
                break
            assert line.startswith(b"*")
            size = int(line[1:])
            args: list[str] = []
            for _ in range(size):
                size_bytes = await reader.readline()
                assert size_bytes.startswith(b"$")
                n = int(size_bytes[1:])
                data = await reader.readexactly(n + 2)
                assert data.endswith(b"\r\n")
                args.append(data[:-2].decode())
            if args[0] == "AUTH":
                assert args == ["AUTH", "default", "fixture-password"]
                answer = b"+OK\r\n"
            elif args[0] == "SCAN":
                assert len(args) == 6 and args[1] == "0"
                kind = "inventory" if "inventory" in args[3] else "lease"
                if kind == "lease":
                    keys = [
                        "briareus:v1:services:test:lease:github:0123456789abcdef",
                        "briareus:v1:services:test:lease:server:0123456789abcdef",
                        "briareus:v1:services:test:lease:custom-provider:abcdef0123456789",
                        "briareus:v1:services:test:lease:analysis:abcdef0123456789",
                        "briareus:v1:services:test:lease:skills-manager:abcdef0123456789",
                    ]
                else:
                    keys = [
                        "briareus:v1:services:test:inventory:github",
                        "briareus:v1:services:test:inventory:server",
                        "briareus:v1:services:test:inventory:custom-provider",
                        "briareus:v1:services:test:inventory:analysis",
                        "briareus:v1:services:test:inventory:skills-manager",
                    ]
                answer = b"*2\r\n$1\r\n0\r\n" + f"*{len(keys)}\r\n".encode()
                for key in keys:
                    answer += f"${len(key)}\r\n{key}\r\n".encode()
            elif args[0] == "GET":
                requested = args[1].rsplit(":", 1)[-1]
                source = {
                    service.id: service
                    for service in (GITHUB, SERVER, CUSTOM, RETIRED, STALE_SKILLS)
                }[requested]
                data = source.model_dump_json().encode()
                answer = f"${len(data)}\r\n".encode() + data + b"\r\n"
            else:
                raise AssertionError("Unexpected Redis opcode")
            writer.write(answer)
            await writer.drain()
    except (ConnectionError, asyncio.IncompleteReadError):
        pass
    finally:
        writer.close()
        await writer.wait_closed()


@asynccontextmanager
async def provider_fixture(
    service: ServiceDefinition,
    *,
    environment: str,
    delay: float = 0,
    probes: dict[str, int] | None = None,
) -> AsyncIterator[str]:
    async def health(_: Request) -> JSONResponse:
        if probes is not None:
            probes[service.id] = probes.get(service.id, 0) + 1
        if delay:
            await asyncio.sleep(delay)
        return JSONResponse(
            {
                "service": service.model_dump(),
                "environment": environment,
                "ready": True,
            }
        )

    port = free_port()
    app = Starlette(routes=[Route("/health/discovery", health)])
    server = FixtureServer(
        uvicorn.Config(
            app,
            host="127.0.0.1",
            port=port,
            log_level="error",
            lifespan="off",
            access_log=False,
        )
    )
    task = asyncio.create_task(server.serve())
    try:
        for _ in range(100):
            if server.started:
                break
            await asyncio.sleep(0.025)
        else:
            raise RuntimeError("Provider fixture not ready")
        yield f"http://127.0.0.1:{port}"
    finally:
        server.should_exit = True
        await asyncio.wait_for(task, 6)


class GatewayDiscoveryContracts(unittest.IsolatedAsyncioTestCase):
    async def test_valkey_lease_and_real_readiness(self) -> None:
        with collector() as sink:
            await self.exercise_discovery(sink)
            records = sink.snapshot()
        expected = [
            "discovery_lease_missing",
            "discovery_identity_mismatch",
            "discovery_registry_unavailable",
        ]
        span_failures = [
            attr.value.string_value
            for span in trace_entries(records)
            if span.name == "gateway.mcp"
            for attr in span.attributes
            if attr.key == "gateway.failure"
        ]
        log_failures = [
            attr.value.string_value
            for entry in log_entries(records)
            if entry.severity_text == "ERROR"
            for attr in entry.attributes
            if attr.key == "gateway.failure"
        ]
        self.assertCountEqual(span_failures, expected)
        self.assertCountEqual(log_failures, expected)

    async def exercise_discovery(self, sink: Collector) -> None:
        redis_server = await asyncio.start_server(redis_connection, "127.0.0.1", 0)
        redis_port = redis_server.sockets[0].getsockname()[1]
        probes: dict[str, int] = {}
        try:
            async with (
                provider_fixture(GITHUB, environment="test", probes=probes) as github,
                provider_fixture(SERVER, environment="test", probes=probes) as server,
                provider_fixture(KNOWLEDGE, environment="test", probes=probes) as knowledge,
                provider_fixture(
                    CUSTOM, environment="different", delay=0.5, probes=probes
                ) as custom,
            ):
                port = free_port()
                env = {
                    "GATEWAY_TEST_MODE": "true",
                    "BIND_HOST": "127.0.0.1",
                    "PORT": str(port),
                    "BRIAREUS_NODE_ID": "fixture",
                    "CONTROL_PANEL_URL": "http://127.0.0.1:1",
                    "CONTROL_PANEL_UI_URL": "http://127.0.0.1:1",
                    "VALKEY_URL": f"redis://127.0.0.1:{redis_port}/0",
                    "VALKEY_USERNAME": "default",
                    "VALKEY_PASSWORD": "fixture-password",
                    "VALKEY_NAMESPACE": "briareus:v1",
                    "DEPLOYMENT_ENVIRONMENT": "test",
                    "OTEL_ENDPOINT": sink.url,
                    "OTEL_BEARER_TOKEN": AUTH.removeprefix("Bearer "),
                    "OTEL_METRIC_EXPORT_INTERVAL_MS": "1000",
                    "GATEWAY_TEST_TARGETS_JSON": json.dumps(
                        {
                            "github": github,
                            "server": server,
                            "custom-provider": custom,
                            "skills-manager": knowledge,
                        }
                    ),
                }
                env.pop("OIDC_ISSUER_URL", None)
                process = await asyncio.create_subprocess_exec(
                    str(BINARY),
                    env=env,
                    stdout=asyncio.subprocess.DEVNULL,
                    stderr=asyncio.subprocess.DEVNULL,
                )
                try:
                    async with httpx.AsyncClient(trust_env=False, timeout=10) as http:
                        for _ in range(150):
                            try:
                                r = await http.get(f"http://127.0.0.1:{port}/health")
                                if r.status_code == 200:
                                    break
                            except httpx.HTTPError:
                                pass
                            if process.returncode is not None:
                                self.fail("Rust process exited before readiness")
                            await asyncio.sleep(0.025)
                        else:
                            self.fail("Rust Gateway did not start")
                        started = time.monotonic()
                        first = await http.post(f"http://127.0.0.1:{port}/svc/github/mcp")
                        elapsed = (time.monotonic() - started) * 1000
                        print(
                            f"cold target discovery: {elapsed:.1f} ms; probes={probes}", flush=True
                        )
                        self.assertEqual(first.status_code, 401)
                        self.assertEqual(probes, {"github": 1})
                        started = time.monotonic()
                        for _ in range(10):
                            self.assertEqual(
                                (
                                    await http.post(f"http://127.0.0.1:{port}/svc/github/mcp")
                                ).status_code,
                                401,
                            )
                        warm_ms = (time.monotonic() - started) * 100
                        print(f"warm target discovery mean: {warm_ms:.2f} ms", flush=True)
                        self.assertEqual(probes, {"github": 1})
                        for path, code in [
                            ("/svc/github/mcp", 401),
                            ("/infrastructure/server/mcp", 401),
                            ("/server/mcp", 404),
                            ("/analysis/mcp", 404),
                            ("/development/skills-manager/mcp", 404),
                            ("/skills/skills-manager/mcp", 404),
                            ("/knowledge/skills-manager/mcp", 401),
                            ("/observability/signoz/mcp", 503),
                            ("/plugins/custom-provider/mcp", 503),
                            ("/svc/nonexistent/mcp", 404),
                        ]:
                            response = await http.post(f"http://127.0.0.1:{port}{path}")
                            with self.subTest(path=path):
                                self.assertEqual(response.status_code, code)
                        redis_server.close()
                        await redis_server.wait_closed()
                        # Cached membership expires in five seconds; outage fails closed.
                        await asyncio.sleep(5.2)
                        response = await http.post(f"http://127.0.0.1:{port}/svc/github/mcp")
                        self.assertEqual(response.status_code, 503)
                finally:
                    process.terminate()
                    await asyncio.wait_for(process.wait(), 6)
        finally:
            redis_server.close()
            await redis_server.wait_closed()


if __name__ == "__main__":
    unittest.main()
