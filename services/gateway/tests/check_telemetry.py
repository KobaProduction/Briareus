"""Gateway OTLP admission contract with synthetic local collectors only."""

from __future__ import annotations

import os
import socket
import subprocess
import threading
import time
import unittest
from collections.abc import Iterator
from contextlib import contextmanager, suppress
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import httpx
from opentelemetry.proto.collector.logs.v1.logs_service_pb2 import ExportLogsServiceRequest
from opentelemetry.proto.collector.metrics.v1.metrics_service_pb2 import ExportMetricsServiceRequest
from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import ExportTraceServiceRequest
from opentelemetry.proto.logs.v1.logs_pb2 import LogRecord
from opentelemetry.proto.trace.v1.trace_pb2 import Span

BINARY = Path(
    os.environ.get(
        "BRIAREUS_TEST_GATEWAY_BINARY",
        str(Path(__file__).resolve().parents[1] / "target/debug/briareus-gateway"),
    )
)
AUTH = "Bearer synthetic-collector-credential"
MARKER = "synthetic-never-export-user-secret"


class Collector:
    def __init__(self, redirect: str = "") -> None:
        self.received: list[tuple[str, bool, bytes]] = []
        self.lock = threading.Lock()
        owner = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, _format: str, *_args: object) -> None:
                pass

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                if length > 1024 * 1024:
                    self.send_error(413)
                    return
                body = self.rfile.read(length)
                with owner.lock:
                    owner.received.append(
                        (self.path, self.headers.get("Authorization") == AUTH, body)
                    )
                self.send_response(307 if redirect else 200)
                if redirect:
                    self.send_header("Location", redirect + "/redirect-target")
                self.send_header("Content-Type", "application/x-protobuf")
                self.send_header("Content-Length", "0")
                self.end_headers()

        self.http = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.http.serve_forever, daemon=True)
        self.thread.start()

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self.http.server_port}"

    def snapshot(self) -> list[tuple[str, bool, bytes]]:
        with self.lock:
            return list(self.received)

    def close(self) -> None:
        self.http.shutdown()
        self.http.server_close()
        self.thread.join(timeout=3)


@contextmanager
def collector(redirect: str = "") -> Iterator[Collector]:
    instance = Collector(redirect)
    try:
        yield instance
    finally:
        instance.close()


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


@contextmanager
def upstream_failure() -> Iterator[str]:
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, _format: str, *_args: object) -> None:
            pass

        def do_GET(self) -> None:
            self.send_response(502)
            self.send_header("Content-Length", "0")
            self.end_headers()

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}"
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=3)


@contextmanager
def gateway(endpoint: str, api_origin: str = "http://127.0.0.1:1") -> Iterator[str]:
    port = free_port()
    base = f"http://127.0.0.1:{port}"
    # Do not inherit real OIDC, provider or telemetry secrets from the terminal.
    env = {
        "PATH": os.environ.get("PATH", ""),
        "HOME": os.environ.get("HOME", "/tmp"),
        "GATEWAY_TEST_MODE": "true",
        "BIND_HOST": "127.0.0.1",
        "PORT": str(port),
        "BRIAREUS_NODE_ID": "test",
        "DEPLOYMENT_ENVIRONMENT": "test",
        "CONTROL_PANEL_URL": api_origin,
        "CONTROL_PANEL_UI_URL": "http://127.0.0.1:1",
        "OTEL_ENDPOINT": endpoint,
        "OTEL_BEARER_TOKEN": AUTH.removeprefix("Bearer "),
        "OTEL_METRIC_EXPORT_INTERVAL_MS": "1000",
    }
    process = subprocess.Popen(
        [str(BINARY)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE
    )
    try:
        with httpx.Client(trust_env=False, timeout=1) as client:
            for _ in range(160):
                if process.poll() is not None:
                    raise RuntimeError("Gateway telemetry fixture exited before readiness")
                with suppress(httpx.HTTPError):
                    if client.get(base + "/health").status_code == 200:
                        break
                time.sleep(0.05)
            else:
                raise RuntimeError("Gateway telemetry fixture readiness timed out")
        yield base
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=15)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=3)
        if process.stderr:
            process.stderr.close()


def log_entries(records: list[tuple[str, bool, bytes]]) -> list[LogRecord]:
    return [
        entry
        for path, _, body in records
        if path == "/v1/logs"
        for resource in ExportLogsServiceRequest.FromString(body).resource_logs
        for scope in resource.scope_logs
        for entry in scope.log_records
    ]


def trace_entries(records: list[tuple[str, bool, bytes]]) -> list[Span]:
    return [
        span
        for path, _, body in records
        if path == "/v1/traces"
        for resource in ExportTraceServiceRequest.FromString(body).resource_spans
        for scope in resource.scope_spans
        for span in scope.spans
    ]


class GatewayTelemetryContract(unittest.TestCase):
    def exercise(self, base: str) -> None:
        with httpx.Client(trust_env=False, timeout=5) as client:
            reply = client.get(
                base + "/api/" + MARKER,
                params={"q": MARKER},
                headers={"Authorization": "Bearer " + MARKER, "Cookie": "secret=" + MARKER},
            )
            self.assertEqual(reply.status_code, 502)
            self.assertEqual(client.get(base + "/unknown/mcp").status_code, 404)
            self.assertEqual(client.post(base + "/svc/github/mcp").status_code, 401)

    def wait_signals(self, sink: Collector) -> list[tuple[str, bool, bytes]]:
        expected = {"/v1/traces", "/v1/metrics", "/v1/logs"}
        for _ in range(150):
            records = sink.snapshot()
            if expected <= {path for path, _, _ in records}:
                return records
            time.sleep(0.08)
        raise AssertionError("Gateway failed to export all three OTLP signals")

    def test_gateway_exports_bounded_sanitized_admission_signals(self) -> None:
        with collector() as sink, gateway(sink.url) as base:
            self.exercise(base)
            records = self.wait_signals(sink)
            for _, authorized, body in records:
                self.assertTrue(authorized)
                self.assertNotIn(MARKER.encode(), body)
                self.assertNotIn(AUTH.removeprefix("Bearer ").encode(), body)
            traces = trace_entries(records)
            self.assertTrue(any(span.name == "gateway.control_panel_api" for span in traces))
            self.assertTrue(all(span.name != "gateway.health" for span in traces))
            phases = [
                {
                    attr.key: attr.value.double_value
                    for attr in span.attributes
                    if attr.key.startswith("gateway.mcp.") and attr.key.endswith("_ms")
                }
                for span in traces
                if span.name == "gateway.mcp"
            ]
            self.assertTrue(any("gateway.mcp.discovery_ms" in fields for fields in phases))
            self.assertTrue(any("gateway.mcp.authorization_ms" in fields for fields in phases))
            self.assertTrue(all("gateway.mcp.relay_ms" not in fields for fields in phases))
            self.assertTrue(all(value >= 0 for fields in phases for value in fields.values()))

            metrics = {
                metric.name
                for path, _, body in records
                if path == "/v1/metrics"
                for resource in ExportMetricsServiceRequest.FromString(body).resource_metrics
                for scope in resource.scope_metrics
                for metric in scope.metrics
            }
            self.assertTrue(
                {"gateway.requests", "gateway.request.errors", "gateway.request.duration"}
                <= metrics
            )
            logs = log_entries(records)
            self.assertTrue(
                any(
                    entry.body.string_value == "Gateway request failed"
                    and entry.severity_text == "ERROR"
                    and entry.severity_number == 17
                    for entry in logs
                )
            )

            self.assert_failure_source(records, "proxy_connect")

    def assert_failure_source(self, records: list[tuple[str, bool, bytes]], expected: str) -> None:
        self.assertIn(
            expected,
            {
                attr.value.string_value
                for span in trace_entries(records)
                if span.name == "gateway.control_panel_api"
                for attr in span.attributes
                if attr.key == "gateway.failure"
            },
        )
        self.assertIn(
            expected,
            {
                attr.value.string_value
                for entry in log_entries(records)
                if entry.severity_text == "ERROR"
                for attr in entry.attributes
                if attr.key == "gateway.failure"
            },
        )

    def test_upstream_http_502_has_distinct_failure_source(self) -> None:
        with (
            upstream_failure() as upstream,
            collector() as sink,
            gateway(sink.url, upstream) as base,
        ):
            self.exercise(base)
            records = self.wait_signals(sink)
            self.assert_failure_source(records, "upstream_http")
            for _, _, body in records:
                self.assertNotIn(MARKER.encode(), body)

    def test_collector_redirect_does_not_forward_authorization(self) -> None:
        with collector() as target, collector(target.url) as sink, gateway(sink.url) as base:
            self.exercise(base)
            self.assertTrue(all(auth for _, auth, _ in self.wait_signals(sink)))
            self.assertEqual(target.snapshot(), [])


if __name__ == "__main__":
    unittest.main()
