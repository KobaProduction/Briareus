from __future__ import annotations

import http.client
import queue
import threading
import time
from collections.abc import Callable, Mapping

from briareus_json_values import StrictModel
from opentelemetry import trace
from opentelemetry.trace import Span, SpanKind, StatusCode


class HttpTransportError(RuntimeError):
    """Raised when the shared HTTP transport cannot complete a request."""


class HttpTransportResponse(StrictModel):
    status: int
    headers: dict[str, str]
    body: bytes
    will_close: bool


ConnectionFactory = Callable[[], http.client.HTTPConnection]


def _record_response_status(span: Span, status: int) -> None:
    span.set_attribute("http.response.status_code", status)
    # This layer observes the HTTP exchange, not the caller's business outcome.
    # An adapter may handle a 404 successfully without failing the parent span.
    if status >= 400:
        span.set_attribute("error.type", str(status))
        span.set_status(StatusCode.ERROR)


class PooledHttpTransport:
    """Small thread-safe HTTP/1.1 connection pool with one reconnect retry."""

    def __init__(
        self,
        connection_factory: ConnectionFactory,
        *,
        max_connections: int = 8,
        acquire_timeout: float = 30.0,
        span_name: str = "provider.http",
        provider: str = "",
    ) -> None:
        self._connection_factory = connection_factory
        self._max_connections = max(1, int(max_connections))
        self._acquire_timeout = float(acquire_timeout)
        self._connections: queue.LifoQueue[http.client.HTTPConnection] = queue.LifoQueue()
        self._connection_count = 0
        self._lock = threading.Lock()
        self._span_name = span_name
        self._provider = provider
        self._tracer = trace.get_tracer("briareus.http-transport")

    @property
    def connection_count(self) -> int:
        with self._lock:
            return self._connection_count

    @property
    def idle_connection_count(self) -> int:
        return self._connections.qsize()

    def _acquire(self) -> http.client.HTTPConnection:
        try:
            return self._connections.get_nowait()
        except queue.Empty:
            pass

        create_new = False
        with self._lock:
            if self._connection_count < self._max_connections:
                self._connection_count += 1
                create_new = True

        if create_new:
            try:
                return self._connection_factory()
            except Exception:
                with self._lock:
                    self._connection_count -= 1
                raise

        try:
            return self._connections.get(timeout=self._acquire_timeout)
        except queue.Empty as exc:
            raise HttpTransportError("timed out waiting for an available HTTP connection") from exc

    def _release(
        self,
        connection: http.client.HTTPConnection,
        *,
        reusable: bool,
    ) -> None:
        if reusable:
            self._connections.put(connection)
            return
        try:
            connection.close()
        finally:
            with self._lock:
                self._connection_count = max(0, self._connection_count - 1)

    def _finish_connection(
        self, connection: http.client.HTTPConnection, fresh: bool, *, reusable: bool
    ) -> None:
        if fresh:
            connection.close()
        else:
            self._release(connection, reusable=reusable)

    def request(
        self,
        method: str,
        target: str,
        *,
        body: bytes | None = None,
        headers: Mapping[str, str] | None = None,
        reconnect_retries: int = 1,
        retry_backoff_seconds: float = 0.0,
        fresh_connection: bool = False,
    ) -> HttpTransportResponse:
        attempts = max(0, int(reconnect_retries)) + 1
        last_error: OSError | http.client.HTTPException | None = None

        attributes: dict[str, object] = {
            "http.request.method": method.upper(),
            "http.retry.max": attempts - 1,
        }
        if self._provider:
            attributes["mcp.provider"] = self._provider

        with self._tracer.start_as_current_span(
            self._span_name,
            kind=SpanKind.CLIENT,
            attributes=attributes,
        ) as span:
            total_pool_wait_ms = 0.0
            for attempt in range(attempts):
                acquire_started = time.monotonic()
                # Reconnecting must bypass other idle sockets: they may all
                # have expired under the same upstream keepalive timeout.
                use_fresh_connection = fresh_connection or attempt > 0
                # Audit writes must not reuse idle sockets that an upstream
                # keepalive timeout may already have closed (BrokenPipe).
                connection = self._connection_factory() if use_fresh_connection else self._acquire()
                total_pool_wait_ms += (time.monotonic() - acquire_started) * 1000
                try:
                    connection.request(
                        method,
                        target,
                        body=body,
                        headers=dict(headers or {}),
                    )
                    response = connection.getresponse()
                    raw = response.read()
                    response_headers = dict(response.headers.items())
                    result = HttpTransportResponse(
                        status=response.status,
                        headers=response_headers,
                        body=raw,
                        will_close=response.will_close,
                    )
                    self._finish_connection(
                        connection, use_fresh_connection, reusable=not response.will_close
                    )
                    _record_response_status(span, response.status)
                    span.set_attribute("http.response.body.size", len(raw))
                    span.set_attribute("http.retry.count", attempt)
                    span.set_attribute("http.pool.wait_ms", total_pool_wait_ms)
                    span.set_attribute("http.pool.connections", self.connection_count)
                    span.set_attribute("http.pool.idle_connections", self.idle_connection_count)
                    return result
                except (OSError, http.client.HTTPException) as exc:
                    last_error = exc
                    self._finish_connection(connection, use_fresh_connection, reusable=False)
                    if attempt + 1 >= attempts:
                        break
                    if retry_backoff_seconds > 0:
                        time.sleep(retry_backoff_seconds * (2**attempt))

            span.set_attribute("http.retry.count", attempts - 1)
            span.set_attribute("http.pool.wait_ms", total_pool_wait_ms)
            raise HttpTransportError(
                f"HTTP request failed after reconnect: {last_error}"
            ) from last_error
