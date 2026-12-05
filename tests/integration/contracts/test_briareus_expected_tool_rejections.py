from __future__ import annotations

import logging
import unittest
from typing import cast
from unittest.mock import MagicMock, patch

import mcp.types as mt
from briareus_hand_runtime.tool_observability import ToolObservabilityMiddleware
from briareus_invocation_events import InvocationEvent
from briareus_telemetry.observability import OpenTelemetrySink
from fastmcp.exceptions import ToolError
from fastmcp.server.middleware import CallNext, MiddlewareContext
from fastmcp.tools import ToolResult
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter
from opentelemetry.trace import StatusCode


class FixtureRejection(ToolError):
    """Expected caller rejection for the shared middleware contract."""

    def __init__(self, message: str) -> None:
        super().__init__(message, log_level=logging.WARNING)


class ExpectedToolTelemetryContracts(unittest.IsolatedAsyncioTestCase):
    async def test_expected_rejection_keeps_audit_error_without_infra_span_error(self) -> None:
        provider = TracerProvider()
        exporter = InMemorySpanExporter()
        provider.add_span_processor(SimpleSpanProcessor(exporter))
        sink = object.__new__(OpenTelemetrySink)
        sink.tracer = provider.get_tracer("expected-tool-rejection-test")
        middleware = ToolObservabilityMiddleware("server", sink)
        context = MiddlewareContext(
            message=mt.CallToolRequestParams(
                name="terminal_exec", arguments={"workspace_id": "fixture", "cwd": "../"}
            )
        )

        async def rejected(_context: MiddlewareContext[mt.CallToolRequestParams]) -> ToolResult:
            raise FixtureRejection("cwd escapes workspace")

        try:
            with (
                patch.object(sink, "record_invocation") as record,
                patch("briareus_hand_runtime.tool_observability.get_http_headers", return_value={}),
                self.assertRaises(FixtureRejection),
            ):
                await middleware.on_call_tool(
                    context, cast(CallNext[mt.CallToolRequestParams, ToolResult], rejected)
                )
            event = cast(InvocationEvent, record.call_args.args[0])
            self.assertEqual(event.status, "error")
            self.assertEqual(event.error_type, "caller_rejected:FixtureRejection")
            self.assertIn("cwd escapes workspace", event.error_message)
            spans = exporter.get_finished_spans()
            self.assertEqual(len(spans), 1)
            self.assertEqual(spans[0].status.status_code, StatusCode.UNSET)
            self.assertEqual((spans[0].attributes or {}).get("mcp.caller_rejection"), True)
            self.assertFalse(spans[0].events)
        finally:
            provider.shutdown()

    async def test_unexpected_failure_keeps_error_span_and_audit(self) -> None:
        provider = TracerProvider()
        exporter = InMemorySpanExporter()
        provider.add_span_processor(SimpleSpanProcessor(exporter))
        sink = object.__new__(OpenTelemetrySink)
        sink.tracer = provider.get_tracer("tool-failure-test")
        middleware = ToolObservabilityMiddleware("server", sink)
        context = MiddlewareContext(message=mt.CallToolRequestParams(name="terminal_exec"))

        async def failed(_context: MiddlewareContext[mt.CallToolRequestParams]) -> ToolResult:
            raise RuntimeError("backend connection lost")

        try:
            with (
                patch.object(sink, "record_invocation") as record,
                patch("briareus_hand_runtime.tool_observability.get_http_headers", return_value={}),
                self.assertRaisesRegex(RuntimeError, "backend connection lost"),
            ):
                await middleware.on_call_tool(
                    context, cast(CallNext[mt.CallToolRequestParams, ToolResult], failed)
                )
            event = cast(InvocationEvent, record.call_args.args[0])
            self.assertEqual(event.status, "error")
            self.assertEqual(event.error_type, "RuntimeError")
            spans = exporter.get_finished_spans()
            self.assertEqual(len(spans), 1)
            self.assertEqual(spans[0].status.status_code, StatusCode.ERROR)
            self.assertEqual((spans[0].attributes or {}).get("error.type"), "RuntimeError")
            self.assertTrue(any(item.name == "exception" for item in spans[0].events))
        finally:
            provider.shutdown()

    def test_caller_rejections_separated_from_infrastructure_error_metric(self) -> None:
        sink = object.__new__(OpenTelemetrySink)
        sink.scope = "server"
        sink.tool_calls = MagicMock()
        sink.tool_duration = MagicMock()
        sink.tool_errors = MagicMock()
        sink.tool_rejections = MagicMock()
        expected = InvocationEvent(
            module="server",
            tool="terminal_exec",
            status="error",
            duration_ms=1.2,
            error_type="caller_rejected:FixtureRejection",
        )
        unexpected = InvocationEvent(
            module="server",
            tool="terminal_exec",
            status="error",
            duration_ms=1.3,
            error_type="RuntimeError",
        )
        sink.record_invocation(expected)
        sink.record_invocation(unexpected)
        self.assertEqual(sink.tool_calls.add.call_count, 2)
        self.assertEqual(sink.tool_rejections.add.call_count, 1)
        self.assertEqual(sink.tool_errors.add.call_count, 1)
        rejection_attrs = sink.tool_rejections.add.call_args.args[1]
        self.assertEqual(rejection_attrs["mcp.status"], "error")
        self.assertEqual(rejection_attrs["mcp.outcome"], "caller_rejected")
        self.assertEqual(rejection_attrs["error.type"], "FixtureRejection")
        infra_attrs = sink.tool_errors.add.call_args.args[1]
        self.assertEqual(infra_attrs["error.type"], "RuntimeError")
        self.assertNotIn("mcp.outcome", infra_attrs)
