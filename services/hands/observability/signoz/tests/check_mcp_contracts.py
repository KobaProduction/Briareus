"""Offline SigNoz MCP contracts: no live credentials, deployments or Docker.

Build with cargo build --locked, then run this file using the V1 Python interpreter.
"""

from __future__ import annotations

import asyncio
import json
import os
import socket
import subprocess
import sys
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

HERE = Path(__file__).resolve()
ROOT = HERE.parents[5]
assert (ROOT / "AGENTS.md").is_file(), "Wrong source root"
sys.path.insert(0, str(ROOT))
from tests.run_briareus_contracts import source_roots  # noqa: E402

sys.path[0:0] = [str(p) for p in source_roots()]
import httpx  # noqa: E402
from fastmcp import Client  # noqa: E402
from fastmcp.client.client import CallToolResult  # noqa: E402
from opentelemetry.proto.collector.logs.v1.logs_service_pb2 import (  # noqa: E402
    ExportLogsServiceRequest,
)

BINARY = Path(
    os.environ.get(
        "BRIAREUS_TEST_SIGNOZ_BINARY", str(HERE.parents[1] / "target/debug/briareus-signoz")
    )
)
PANEL_TOKEN = "synthetic-panel-token"
SIGNOZ_KEY = "synthetic-signoz-api-key"
RULE_ID = "018f0000-0000-7000-8000-000000000001"
RULE_REVISION = "2026-12-06T00:00:00Z"
RULE = {
    "id": RULE_ID,
    "updateAt": RULE_REVISION,
    "alert": "fixture",
    "alertType": "logs_based_alert",
    "ruleType": "threshold_rule",
    "schemaVersion": "v2alpha1",
    "disabled": True,
    "condition": {
        "compositeQuery": {
            "queries": [{"type": "builder_query", "spec": {"name": "A", "signal": "logs"}}]
        },
        "thresholds": {
            "kind": "basic",
            "spec": [
                {
                    "name": "warning",
                    "channels": ["old"],
                    "target": 1,
                    "op": "above",
                    "matchType": "atleast_once",
                }
            ],
        },
    },
    "evaluation": {"kind": "rolling", "spec": {"evalWindow": "5m", "frequency": "1m"}},
    "notificationSettings": {"usePolicy": True},
}
WRITES = {
    "signoz_create_alert",
    "signoz_update_alert",
    "signoz_set_alert_enabled",
    "signoz_delete_alert",
    "signoz_test_alert_notification",
}
ALERT_READS = {
    "signoz_list_alert_rules",
    "signoz_get_alert_rule",
    "signoz_list_triggered_alerts",
    "signoz_get_alert_history",
    "signoz_list_notification_channels",
    "signoz_preview_alert",
}


class Recorder:
    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.requests: list[tuple[str, str, object]] = []
        self.writes = False
        self.delivery = False
        self.logical_failure = False
        self.create_status = 201

    def add(self, method: str, path: str, value: object) -> None:
        with self.lock:
            self.requests.append((method, path, value))


def alert_get_payload(path: str) -> object | None:
    data = {
        "/api/v2/rules": [RULE],
        f"/api/v2/rules/{RULE_ID}": RULE,
        f"/api/v2/rules/{RULE_ID}/history/timeline": {"items": [], "total": 0},
        "/api/v1/alerts": [],
        "/api/v2/notification_channels": {
            "channels": [
                {
                    "id": "fixture",
                    "displayName": "fixture-channel",
                    "kind": "telegram",
                    "config": {"token": "must-not-leak"},
                }
            ],
            "total": 1,
        },
    }
    if path in data:
        return {"status": "success", "data": data[path]}
    return None


def mutation_response(payload: object, status: int, logical_failure: bool) -> tuple[object, int]:
    if status >= 400:
        return {"status": "error", "error": {"message": "synthetic-private-upstream-error"}}, status
    if logical_failure:
        return {"status": "error", "error": {"message": "must-not-leak-logical-error"}}, 200
    return {"status": "success", "data": payload}, status


def make_server(role: str, recorder: Recorder, signoz_url: str = "") -> ThreadingHTTPServer:
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, _format: str, *_args: object) -> None:
            pass

        def respond(self, payload: object, status: int = 200) -> None:
            body = json.dumps(payload).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def respond_mutation(self, payload: object, status: int = 200) -> None:
            body, code = mutation_response(payload, status, recorder.logical_failure)
            self.respond(body, code)

        def authorized(self) -> bool:
            if role == "panel":
                return self.headers.get("Authorization") == f"Bearer {PANEL_TOKEN}"
            return self.headers.get("SIGNOZ-API-KEY") == SIGNOZ_KEY

        def do_GET(self) -> None:
            if not self.authorized():
                self.respond({}, 401)
                return
            recorder.add("GET", self.path, None)
            path = urlsplit(self.path).path
            account = {
                "id": "test-id",
                "alias": "fixture",
                "provider": "signoz",
                "auth_type": "signoz_api_key",
                "base_url": signoz_url,
                "credential": SIGNOZ_KEY,
                "verify_tls": True,
                "enabled": True,
                "created_at": "created",
                "updated_at": "updated",
            }
            if role == "panel" and path == "/internal/accounts":
                self.respond({"accounts": [account], "count": 1})
            elif role == "panel" and path == "/internal/accounts/test-id/resolve":
                self.respond(account)
            elif role == "panel" and path == "/internal/runtime-settings/signoz":
                self.respond(
                    {
                        "account_id": "test-id",
                        "account_revision": "updated",
                        "writes_enabled": recorder.writes,
                        "test_notifications_enabled": recorder.delivery,
                    }
                )
            elif role == "signoz" and (result := alert_get_payload(path)) is not None:
                self.respond(result)
            elif role == "signoz" and path.startswith("/api/v1/fields/"):
                self.respond({"data": {"path": self.path}})
            else:
                self.respond({}, 404)

        def do_POST(self) -> None:
            if not self.authorized():
                self.respond({}, 401)
                return
            length = int(self.headers.get("Content-Length", "0"))
            payload = json.loads(self.rfile.read(length))
            recorder.add("POST", self.path, payload)
            if role == "panel" and urlsplit(self.path).path == "/internal/events/batch":
                self.send_response(204)
                self.send_header("Content-Length", "0")
                self.end_headers()
            elif role == "signoz" and urlsplit(self.path).path in (
                "/api/v5/query_range",
                "/api/v1/services",
            ):
                self.respond({"data": {"request": payload}})
            elif role == "signoz" and self.path == "/api/v2/rules":
                self.respond_mutation(RULE, recorder.create_status)
            elif role == "signoz" and self.path == "/api/v2/rules/test":
                self.respond(
                    {"status": "success", "data": {"alertCount": 1, "message": "notification sent"}}
                )
            else:
                self.respond({}, 404)

        def do_PATCH(self) -> None:
            if not self.authorized():
                self.respond({}, 401)
                return
            payload = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
            recorder.add("PATCH", self.path, payload)
            self.respond_mutation({**RULE, **payload})

        def do_DELETE(self) -> None:
            if not self.authorized():
                self.respond({}, 401)
                return
            recorder.add("DELETE", self.path, None)
            if recorder.logical_failure:
                self.respond_mutation(None)
                return
            self.send_response(204)
            self.send_header("Content-Length", "0")
            self.end_headers()

    return ThreadingHTTPServer(("127.0.0.1", 0), Handler)


def make_otel_collector(recorder: Recorder) -> ThreadingHTTPServer:
    """Local fake OTLP collector; only safe path/count/secret-absence is retained."""

    class Collector(BaseHTTPRequestHandler):
        def log_message(self, _format: str, *_args: object) -> None:
            pass

        def do_POST(self) -> None:
            size = int(self.headers.get("Content-Length", "0"))
            body = self.rfile.read(size)
            recorder.add(
                "OTLP",
                self.path,
                {
                    "size": size,
                    "authorized": self.headers.get("Authorization")
                    == "Bearer synthetic-otel-token",
                    "contains_provider_key": SIGNOZ_KEY.encode() in body,
                    "contains_panel_token": PANEL_TOKEN.encode() in body,
                    "contains_filter": b"severity_text = " in body,
                    "log_classifications": [
                        (
                            entry.severity_text,
                            entry.severity_number,
                            {a.key: a.value.string_value for a in entry.attributes},
                        )
                        for resource in ExportLogsServiceRequest.FromString(body).resource_logs
                        for scope in resource.scope_logs
                        for entry in scope.log_records
                    ]
                    if self.path == "/v1/logs"
                    else [],
                    "log_severities": [
                        (entry.severity_text, entry.severity_number)
                        for resource in ExportLogsServiceRequest.FromString(body).resource_logs
                        for scope in resource.scope_logs
                        for entry in scope.log_records
                    ]
                    if self.path == "/v1/logs"
                    else [],
                },
            )
            self.send_response(200)
            self.send_header("Content-Length", "0")
            self.end_headers()

    return ThreadingHTTPServer(("127.0.0.1", 0), Collector)


def spare_port() -> int:
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return int(listener.getsockname()[1])


class SigNozContracts(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        if not BINARY.exists():
            raise RuntimeError("Build the SigNoz binary before MCP parity tests")
        cls.recorder = Recorder()
        cls.signoz = make_server("signoz", cls.recorder)
        cls.otel = make_otel_collector(cls.recorder)
        cls.signoz_url = f"http://127.0.0.1:{cls.signoz.server_port}"
        cls.panel = make_server("panel", cls.recorder, cls.signoz_url)
        for server in (cls.signoz, cls.panel, cls.otel):
            threading.Thread(target=server.serve_forever, daemon=True).start()
        cls.port = spare_port()
        env = {
            **os.environ,
            "BRIAREUS_SERVICE_TOKEN": PANEL_TOKEN,
            "CONTROL_PANEL_URL": f"http://127.0.0.1:{cls.panel.server_port}",
            "PORT": str(cls.port),
            "PRIVATE_MCP_ALLOWED_HOSTS": "127.0.0.1:*",
            "RUST_MCP_AUDIT_ENABLED": "true",
            "RUST_MCP_AUDIT_QUEUE_ENTRIES": "8",
            "OTEL_ENDPOINT": f"http://127.0.0.1:{cls.otel.server_port}",
            "OTEL_BEARER_TOKEN": "synthetic-otel-token",
            "OTEL_METRIC_EXPORT_INTERVAL_MS": "1000",
            "OTEL_SERVICE_NAME": "briareus-signoz-test",
            "DEPLOYMENT_ENVIRONMENT": "test",
        }
        cls.process = subprocess.Popen(
            [str(BINARY)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env
        )
        for _ in range(120):
            if cls.process.poll() is not None:
                raise RuntimeError("SigNoz MCP stopped before readiness")
            try:
                if httpx.get(f"http://127.0.0.1:{cls.port}/health", timeout=0.3).status_code == 200:
                    break
            except httpx.HTTPError:
                pass
            time.sleep(0.05)
        else:
            raise RuntimeError("SigNoz MCP readiness timed out")

    @classmethod
    def tearDownClass(cls) -> None:
        if hasattr(cls, "process"):
            cls.process.terminate()
            try:
                cls.process.wait(timeout=4)
            except subprocess.TimeoutExpired:
                cls.process.kill()
                cls.process.wait(timeout=4)
        for server in (
            getattr(cls, "panel", None),
            getattr(cls, "signoz", None),
            getattr(cls, "otel", None),
        ):
            if server:
                server.shutdown()
                server.server_close()

    def test_mcp_and_wire_contract(self) -> None:
        asyncio.run(self.check_mcp())

    async def check_otel_export(self) -> None:
        # The official OTel exporter must emit all three signals with only
        # static tool outcomes, not payloads or credentials, to our fake collector.
        signals = []
        severities = set()
        expected = {("WARNING", 13), ("ERROR", 17)}
        for _ in range(100):
            with self.recorder.lock:
                signals = [
                    (path, payload)
                    for method, path, payload in self.recorder.requests
                    if method == "OTLP"
                ]
            severities = {
                severity
                for path, payload in signals
                if path == "/v1/logs"
                for severity in payload["log_severities"]
            }
            if {"/v1/traces", "/v1/logs", "/v1/metrics"} <= {
                path for path, _ in signals
            } and expected <= severities:
                break
            await asyncio.sleep(0.06)
        self.assertEqual({path for path, _ in signals}, {"/v1/traces", "/v1/logs", "/v1/metrics"})
        self.assertEqual(severities, expected)
        for path, safe in signals:
            self.assertGreater(safe["size"], 0, path)
            self.assertTrue(safe["authorized"], path)
            self.assertFalse(safe["contains_provider_key"], path)
            self.assertFalse(safe["contains_panel_token"], path)
            self.assertFalse(safe["contains_filter"], path)

    async def check_mcp(self) -> None:
        async with Client(f"http://127.0.0.1:{self.port}/mcp", timeout=8) as mcp:
            tools = await mcp.list_tools()
            names = {t.name for t in tools}
            expected = {
                "signoz_sources",
                "signoz_connection",
                "signoz_search_logs",
                "signoz_search_traces",
                "signoz_query_telemetry",
                "signoz_list_services",
                "signoz_field_keys",
                "signoz_field_values",
            }
            expected |= WRITES | ALERT_READS
            self.assertEqual(names, expected)
            tools_by_name = {t.name: t for t in tools}
            for name in expected - {"signoz_sources"}:
                self.assertIn("account_id", tools_by_name[name].input_schema["required"])

            unwrapped_schema = {"type": "object", "additionalProperties": {}}
            wrapped_schema = {
                "type": "object",
                "properties": {"result": {}},
                "required": ["result"],
                "x-fastmcp-wrap-result": True,
            }
            for name in {"signoz_sources", "signoz_connection"}:
                self.assertEqual(tools_by_name[name].output_schema, unwrapped_schema)
            for name in expected - {"signoz_sources", "signoz_connection"}:
                self.assertEqual(tools_by_name[name].output_schema, wrapped_schema)

            sources = await mcp.call_tool("signoz_sources", {})
            self.assertFalse(sources.is_error)
            self.assertEqual(sources.structured_content["count"], 1)
            self.assertNotIn(SIGNOZ_KEY, str(sources.structured_content))

            a = {"account_id": "test-id"}
            connection = await mcp.call_tool("signoz_connection", a)
            self.assertTrue(connection.structured_content["credential_configured"])
            self.assertNotIn(SIGNOZ_KEY, str(connection.structured_content))

            # Independent wire fixtures preserve the public provider query contract.
            fixtures = HERE.parent / "fixtures"
            expected_logs = json.loads((fixtures / "logs_query.json").read_text())
            expected_traces = json.loads((fixtures / "traces_query.json").read_text())
            q = {
                **a,
                "start_ms": 100,
                "end_ms": 200,
                "limit": 17,
                "offset": 2,
                "filter_expression": "severity_text = 'ERROR'",
            }
            logs = await mcp.call_tool("signoz_search_logs", q)
            self.assertEqual(logs.structured_content["result"]["data"]["request"], expected_logs)
            q["filter_expression"] = "service.name = 'api'"
            traces = await mcp.call_tool("signoz_search_traces", q)
            self.assertEqual(
                traces.structured_content["result"]["data"]["request"],
                expected_traces,
            )
            query = {"requestType": "raw", "variables": {}, "compositeQuery": {"queries": []}}
            telemetry = await mcp.call_tool("signoz_query_telemetry", {**a, "query": query})
            self.assertEqual(telemetry.structured_content["result"]["data"]["request"], query)

            services = await mcp.call_tool(
                "signoz_list_services",
                {**a, "start": "2026-11-11T00:00:00Z", "end": "1794441600000"},
            )
            self.assertEqual(
                services.structured_content["result"]["data"]["request"],
                {"start": "1794355200000000000", "end": "1794441600000000000"},
            )
            keys = await mcp.call_tool(
                "signoz_field_keys", {**a, "signal": "logs", "search_text": "http"}
            )
            self.assertIn("searchText=http", keys.structured_content["result"]["data"]["path"])
            values = await mcp.call_tool(
                "signoz_field_values", {**a, "signal": "logs", "name": "service.name"}
            )
            self.assertIn("name=service.name", values.structured_content["result"]["data"]["path"])
            for response in [logs, traces, telemetry, services, keys, values]:
                self.assertEqual(
                    json.loads(response.content[0].text),
                    response.structured_content["result"],
                    "Raw JSON text and wrapped structured result",
                )
            invalid = await mcp.call_tool(
                "signoz_search_logs", {**a, "start_ms": 200, "end_ms": 100}, raise_on_error=False
            )
            self.assertTrue(invalid.is_error)
            self.assertNotIn(SIGNOZ_KEY, str(invalid))
            missing = await mcp.call_tool(
                "signoz_connection", {"account_id": "missing"}, raise_on_error=False
            )
            self.assertTrue(missing.is_error)
            self.assertNotIn(PANEL_TOKEN, str(missing))

        # Check the actual private audit POST, not merely a mock reporter.
        # All tool outcomes (including failures) are required; no queries,
        # filters, credentials, or provider response body may enter history.
        events = []
        for _ in range(40):
            await asyncio.sleep(0.05)
            with self.recorder.lock:
                events = [
                    entry
                    for method, path, payload in self.recorder.requests
                    if method == "POST" and path == "/internal/events/batch"
                    for entry in payload["events"]
                ]
            if len(events) >= 10:
                break
        self.assertGreaterEqual(len(events), 10, "Audit worker must flush all 10 calls")
        async with httpx.AsyncClient(timeout=4.0, trust_env=False) as http:
            counters = (await http.get(f"http://127.0.0.1:{self.port}/health/observability")).json()
        self.assertTrue(counters["enabled"])
        self.assertTrue(counters["otel_enabled"])
        self.assertGreaterEqual(counters["accepted_events"], 10)
        self.assertGreaterEqual(counters["accepted_batches"], 1)
        self.assertEqual(counters["queued_events"], 0)
        self.assertEqual(counters["failed_batches"], 0)
        self.assertEqual(counters["dropped_events"], 0)
        for prohibited in (PANEL_TOKEN, SIGNOZ_KEY, "test-id", "logs", "provider"):
            self.assertNotIn(prohibited, json.dumps(counters))
        by_tool = {event["tool"]: event for event in events}
        self.assertEqual(by_tool["signoz_search_logs"]["status"], "error")
        self.assertEqual(by_tool["signoz_connection"]["status"], "error")
        self.assertEqual(by_tool["signoz_sources"]["status"], "success")
        self.assertEqual(by_tool["signoz_field_keys"]["status"], "success")
        self.assertEqual(by_tool["signoz_field_keys"]["account_id"], "test-id")
        for event in events:
            self.assertEqual(event["module"], "signoz")
            self.assertIn(event["status"], {"success", "error"})
            self.assertGreaterEqual(event["duration_ms"], 0)
            self.assertEqual(
                json.loads(event["arguments_json"])["detail"],
                "Rust Hand arguments omitted from audit",
            )
            if event["status"] == "success":
                self.assertEqual(
                    json.loads(event["result_json"])["detail"],
                    "Rust Hand result omitted from audit",
                )
        encoded = json.dumps(events)
        for private in (
            PANEL_TOKEN,
            SIGNOZ_KEY,
            "severity_text = 'ERROR'",
            "service.name = 'api'",
            '"requestType":"raw"',
        ):
            self.assertNotIn(private, encoded)

        await self.check_otel_export()

        self.assertTrue(
            all(
                t.annotations and bool(t.annotations.read_only_hint) == (t.name not in WRITES)
                for t in tools
            ),
            "MCP tools must advertise accurate mutation metadata",
        )

        await self.check_alerts()
        await self.check_mutation_acknowledgements()
        await self.check_provider_failure_classification()
        status = await asyncio.to_thread(Path(f"/proc/{self.process.pid}/status").read_text)
        rss = next((x.split()[1] for x in status.splitlines() if x.startswith("VmRSS:")), "unknown")
        print(f"SigNoz MCP: 19/19 tools, query contracts; VmRSS_kib={rss}")

    async def check_alerts(self) -> None:
        a = {"account_id": "test-id"}
        rule = {**a, "rule_id": RULE_ID, "expected_updated_at": RULE_REVISION, "confirm": True}
        async with Client(f"http://127.0.0.1:{self.port}/mcp", timeout=8) as mcp:

            async def call(
                name: str, args: dict[str, object], success: bool = True
            ) -> CallToolResult:
                result = await mcp.call_tool(name, args, raise_on_error=False)
                self.assertEqual(not result.is_error, success, str(result))
                return result

            def mutations() -> list[tuple[str, str, object]]:
                with self.recorder.lock:
                    return [
                        x
                        for x in self.recorder.requests
                        if x[0] in ("PATCH", "DELETE", "POST") and x[1].startswith("/api/v2/rules")
                    ]

            before = len(mutations())
            listing = await call("signoz_list_alert_rules", a)
            self.assertEqual(listing.structured_content["result"]["data"]["total"], 1)
            await call("signoz_get_alert_rule", {**a, "rule_id": RULE_ID})
            channels = await call("signoz_list_notification_channels", a)
            self.assertNotIn("must-not-leak", str(channels))
            await call("signoz_list_triggered_alerts", a)
            await call(
                "signoz_get_alert_history", {**a, "rule_id": RULE_ID, "start_ms": 1, "end_ms": 2}
            )
            payload = {k: v for k, v in RULE.items() if k not in ("id", "updateAt")}
            await call("signoz_preview_alert", {**a, "rule": payload, "start_ms": 1, "end_ms": 2})
            await call("signoz_set_alert_enabled", {**rule, "enabled": True}, False)
            await call("signoz_create_alert", {**a, "rule": payload, "confirm": True}, False)
            self.assertEqual(len(mutations()), before)
            self.recorder.writes = True
            try:
                await call(
                    "signoz_set_alert_enabled",
                    {**rule, "expected_updated_at": "stale", "enabled": True},
                    False,
                )
                await call(
                    "signoz_set_alert_enabled", {**rule, "confirm": False, "enabled": True}, False
                )
                self.assertEqual(len(mutations()), before)
                await call("signoz_create_alert", {**a, "rule": payload, "confirm": True})
                await call(
                    "signoz_update_alert", {**rule, "patch": {"description": "fixture update"}}
                )
                await call("signoz_set_alert_enabled", {**rule, "enabled": True})
                test = {
                    **rule,
                    "channel": "fixture-channel",
                    "request_id": "18f00000-0000-4000-8000-000000000001",
                }
                await call("signoz_test_alert_notification", test, False)
                self.assertEqual(len(mutations()), before + 3)
                self.recorder.delivery = True
                await call("signoz_test_alert_notification", test)
                await call("signoz_test_alert_notification", test, False)
                sent = mutations()[-1]
                self.assertEqual(sent[1], "/api/v2/rules/test")
                self.assertNotEqual(sent[2]["alert"], RULE["alert"])
                self.assertFalse(sent[2]["notificationSettings"]["usePolicy"])
                self.assertEqual(
                    sent[2]["condition"]["thresholds"]["spec"][0]["channels"], ["fixture-channel"]
                )
                await call("signoz_delete_alert", rule)
                self.assertEqual(len(mutations()), before + 5)
            finally:
                self.recorder.writes = False
                self.recorder.delivery = False
            await call("signoz_set_alert_enabled", {**rule, "enabled": True}, False)
            self.assertEqual(len(mutations()), before + 5)

    async def check_mutation_acknowledgements(self) -> None:
        account = {"account_id": "test-id"}
        rule = {
            **account,
            "rule_id": RULE_ID,
            "expected_updated_at": RULE_REVISION,
            "confirm": True,
        }
        payload = {k: v for k, v in RULE.items() if k not in ("id", "updateAt")}
        self.recorder.writes = True
        self.recorder.logical_failure = True
        try:
            async with Client(f"http://127.0.0.1:{self.port}/mcp", timeout=8) as mcp:
                for tool, args in (
                    ("signoz_create_alert", {**account, "rule": payload, "confirm": True}),
                    ("signoz_update_alert", {**rule, "patch": {"description": "fixture"}}),
                    ("signoz_set_alert_enabled", {**rule, "enabled": True}),
                    ("signoz_delete_alert", rule),
                ):
                    result = await mcp.call_tool(tool, args, raise_on_error=False)
                    self.assertTrue(result.is_error, tool)
                    self.assertNotIn("must-not-leak-logical-error", str(result))
        finally:
            self.recorder.logical_failure = False
            self.recorder.writes = False

    async def check_provider_failure_classification(self) -> None:
        # Same tool and request, different real provider outcomes. The local
        # HTTP fixture never sends a notification or touches a live rule.
        payload = {k: v for k, v in RULE.items() if k not in ("id", "updateAt")}
        self.recorder.writes = True
        try:
            async with Client(f"http://127.0.0.1:{self.port}/mcp", timeout=8) as mcp:
                for status in (403, 400, 503):
                    self.recorder.create_status = status
                    result = await mcp.call_tool(
                        "signoz_create_alert",
                        {"account_id": "test-id", "rule": payload, "confirm": True},
                        raise_on_error=False,
                    )
                    self.assertTrue(result.is_error)
                    self.assertIn(f"HTTP {status}", str(result))
                    self.assertNotIn("synthetic-private-upstream-error", str(result))
                self.recorder.create_status = 201
                invalid = json.loads(json.dumps(payload))
                invalid["notificationSettings"]["usePolicy"] = False
                invalid["condition"]["thresholds"]["spec"][0]["channels"] = []
                with self.recorder.lock:
                    before = sum(
                        x[0] == "POST" and x[1] == "/api/v2/rules" for x in self.recorder.requests
                    )
                result = await mcp.call_tool(
                    "signoz_create_alert",
                    {"account_id": "test-id", "rule": invalid, "confirm": True},
                    raise_on_error=False,
                )
                self.assertTrue(result.is_error)
                self.assertIn("requires a channel", str(result))
                with self.recorder.lock:
                    after = sum(
                        x[0] == "POST" and x[1] == "/api/v2/rules" for x in self.recorder.requests
                    )
                self.assertEqual(before, after)
        finally:
            self.recorder.writes = False
            self.recorder.create_status = 201
        expected = {
            ("WARNING", 13, "Forbidden", "caller_rejected"),
            ("ERROR", 17, "400", "error"),
            ("ERROR", 17, "503", "error"),
        }
        seen = set()
        for _ in range(100):
            with self.recorder.lock:
                seen = {
                    (severity, number, attrs.get("error.type"), attrs.get("mcp.outcome"))
                    for method, path, item in self.recorder.requests
                    if method == "OTLP" and path == "/v1/logs"
                    for severity, number, attrs in item["log_classifications"]
                    if attrs.get("mcp.tool") == "signoz_create_alert"
                }
            if expected <= seen:
                break
            await asyncio.sleep(0.06)
        self.assertTrue(expected <= seen, str(seen))
        self.assertNotIn(("ERROR", 17, "Forbidden", "error"), seen)


if __name__ == "__main__":
    unittest.main()
