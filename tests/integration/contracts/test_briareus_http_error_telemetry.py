"""Regression for #564: HTTP error status and failed tool accounting."""

from __future__ import annotations

import http.client
import unittest
from unittest.mock import MagicMock

from briareus_http_transport.http_transport import PooledHttpTransport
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
                    "GET",
                    "/fixture?private=synthetic-secret",
                    headers={"Authorization": "Bearer synthetic-secret"},
                )
                self.assertEqual(response.status, status)
                connection.request.assert_called_once()
                (span,) = self.exporter.get_finished_spans()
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
