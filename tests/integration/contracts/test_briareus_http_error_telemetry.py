"""Regression for #564: HTTP error status and failed tool accounting."""

from __future__ import annotations

import http.client
import json
import unittest
from unittest.mock import MagicMock, patch

from briareus_github.github_identity import GitHubPrettyIdentityClient
from briareus_hand_runtime.tool_observability import ToolObservabilityMiddleware
from briareus_http_transport.http_transport import PooledHttpTransport
from briareus_telemetry.observability import OpenTelemetrySink
from fastmcp import Client, FastMCP
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter
from opentelemetry.trace import SpanKind, StatusCode


class HttpErrorTelemetryContracts(unittest.IsolatedAsyncioTestCase):
    def setUp(self) -> None:
        self.provider = TracerProvider()
        self.exporter = InMemorySpanExporter()
        self.provider.add_span_processor(SimpleSpanProcessor(self.exporter))
        self.addCleanup(self.provider.shutdown)
        self.tracer = self.provider.get_tracer("http-error-telemetry-fixture")

    def transport(self, status: int, data: bytes = b"{}") -> tuple[PooledHttpTransport, MagicMock]:
        response = MagicMock(spec=http.client.HTTPResponse)
        response.status = status
        response.read.return_value = data
        response.headers = {
            "X-RateLimit-Remaining": "6848",
            "X-RateLimit-Resource": "core",
            "X-GitHub-Request-Id": "ABCD:1234",
        }
        response.will_close = False
        connection = MagicMock(spec=http.client.HTTPConnection)
        connection.getresponse.return_value = response
        transport = PooledHttpTransport(lambda: connection, span_name="provider.github.http")
        transport._tracer = self.tracer
        return transport, connection

    def test_client_span_status_does_not_change_http_result(self) -> None:
        for status in (200, 201, 204, 302, 400, 403, 404, 429, 500, 503):
            with self.subTest(status=status):
                self.exporter.clear()
                transport, connection = self.transport(status)
                response = transport.request(
                    "GET", "/fixture?private=synthetic-secret",
                    headers={"Authorization": "Bearer synthetic-secret"},
                )
                self.assertEqual(response.status, status)
                connection.request.assert_called_once()
                span, = self.exporter.get_finished_spans()
                self.assertEqual(span.kind, SpanKind.CLIENT)
                self.assertEqual(span.attributes["http.response.status_code"], status)
                if status >= 400:
                    self.assertEqual(span.status.status_code, StatusCode.ERROR)
                    self.assertEqual(span.attributes["error.type"], str(status))
                else:
                    self.assertEqual(span.status.status_code, StatusCode.UNSET)
                    self.assertNotIn("error.type", span.attributes)
                self.assertIsNone(span.status.description)
                self.assertNotIn("synthetic-secret", str(span.attributes))
                self.assertFalse(span.events)

    def test_allowed_provider_error_does_not_fail_parent_operation(self) -> None:
        transport, connection = self.transport(404)
        client = GitHubPrettyIdentityClient(account_id="fixture", token="synthetic-secret")
        client._transport = transport
        with self.tracer.start_as_current_span("fixture.check_existence"):
            status, _ = client._request(
                "GET", "https://api.github.com/repos/fixture/missing",
                token="synthetic-secret", allowed_errors={404},
            )
            self.assertEqual(status, 404)
        connection.request.assert_called_once()
        spans = {s.name: s for s in self.exporter.get_finished_spans()}
        http = spans["provider.github.http"]
        parent = spans["fixture.check_existence"]
        self.assertEqual(http.status.status_code, StatusCode.ERROR)
        self.assertEqual(http.attributes["error.type"], "404")
        self.assertEqual(parent.status.status_code, StatusCode.UNSET)
        self.assertNotIn("error.type", parent.attributes)

    async def test_real_creation_adapter_reports_failed_tool_and_http_child(self) -> None:
        for status in (201, 403):
            with self.subTest(status=status):
                self.exporter.clear()
                await self._exercise_creation(status)

    async def _exercise_creation(self, status: int) -> None:
        data = (
            {"name": "fixture-copy", "full_name": "fixture/fixture-copy",
             "owner": {"login": "fixture"}, "private": True}
            if status == 201 else {"message": "Rate Limit Exceeded"}
        )
        transport, connection = self.transport(status, json.dumps(data).encode())
        client = GitHubPrettyIdentityClient(account_id="fixture", token="synthetic-secret")
        client._transport = transport
        sink = object.__new__(OpenTelemetrySink)
        sink.scope = "github"
        sink.tracer = self.tracer
        sink.tool_calls = MagicMock()
        sink.tool_duration = MagicMock()
        sink.tool_errors = MagicMock()
        sink.tool_rejections = MagicMock()
        mcp = FastMCP("fixture", middleware=[ToolObservabilityMiddleware("github", sink)])

        @mcp.tool
        def create_repository() -> dict:
            return client.create_repository("fixture", "fixture-copy")

        with patch.object(
            client, "_repository_creation_target",
            return_value=("/user/repos", "synthetic-secret", "installation"),
        ):
            async with Client(mcp) as caller:
                result = await caller.call_tool_mcp("create_repository", {})
        failed = status == 403
        self.assertEqual(result.is_error, failed)
        connection.request.assert_called_once()
        spans = {s.name: s for s in self.exporter.get_finished_spans()}
        http = spans["provider.github.http"]
        tool = spans["mcp.tool.create_repository"]
        self.assertEqual(http.parent.span_id, tool.context.span_id)
        expected = StatusCode.ERROR if failed else StatusCode.UNSET
        self.assertEqual(http.status.status_code, expected)
        self.assertEqual(tool.status.status_code, expected)
        self.assertEqual(sink.tool_errors.add.call_count, int(failed))
        self.assertEqual(sink.tool_calls.add.call_count, 1)
        sink.tool_rejections.add.assert_not_called()
        if failed:
            self.assertIn("remaining=6848", str(result.content))
            self.assertIn("request_id=ABCD:1234", str(result.content))
            self.assertEqual(http.attributes["error.type"], "403")
        self.assertNotIn("synthetic-secret", str(http.attributes))
