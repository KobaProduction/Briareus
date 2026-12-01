from __future__ import annotations

import asyncio
import time
from collections.abc import Awaitable, Callable
from contextlib import suppress
from types import TracebackType
from typing import Protocol, Self

from briareus_json_values import JsonObject
from fastmcp.client.client import CallToolResult
from fastmcp.exceptions import ToolError
from mcp import MCPError
from mcp.types import Tool
from opentelemetry import trace


class SessionClient(Protocol):
    """The transport-independent client operations owned by this session pool."""

    async def __aenter__(self) -> Self: ...

    async def __aexit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        traceback: TracebackType | None,
        /,
    ) -> None: ...

    def call_tool(
        self,
        name: str,
        arguments: JsonObject | None = None,
        *,
        timeout: float | None = None,
    ) -> Awaitable[CallToolResult]: ...

    async def list_tools(self) -> list[Tool]: ...


ClientFactory = Callable[[], SessionClient]


class _PersistentClient:
    def __init__(self, factory: ClientFactory, *, name: str) -> None:
        self.factory = factory
        self.name = name
        self.client: SessionClient | None = None
        self.connected = False
        self.connect_count = 0
        self._connect_lock = asyncio.Lock()

    async def ensure_connected(self) -> SessionClient:
        if self.connected and self.client is not None:
            trace.get_current_span().set_attribute("mcp.backend.session_reused", True)
            return self.client
        async with self._connect_lock:
            if self.connected and self.client is not None:
                trace.get_current_span().set_attribute("mcp.backend.session_reused", True)
                return self.client
            trace.get_current_span().set_attribute("mcp.backend.session_reused", False)
            client = self.factory()
            await client.__aenter__()
            self.client = client
            self.connected = True
            self.connect_count += 1
            return client

    async def reset(self) -> None:
        async with self._connect_lock:
            client = self.client
            self.client = None
            was_connected = self.connected
            self.connected = False
            if client is not None and was_connected:
                with suppress(Exception):
                    await client.__aexit__(None, None, None)

    async def close(self) -> None:
        await self.reset()


class PersistentMcpClientPool:
    """Small process-lifetime pool of reusable FastMCP client sessions."""

    def __init__(
        self,
        factory: ClientFactory,
        *,
        name: str,
        size: int = 2,
        preserve_session_error_codes: frozenset[int] = frozenset(),
        preserve_tool_errors: bool = False,
    ) -> None:
        if size < 1:
            raise ValueError("MCP client pool size must be >= 1")
        self.name = name
        self._preserve_session_error_codes = preserve_session_error_codes
        self._preserve_tool_errors = preserve_tool_errors
        self._queue: asyncio.Queue[_PersistentClient] = asyncio.Queue(maxsize=size)
        self._clients = tuple(
            _PersistentClient(factory, name=f"{name}-{index + 1}") for index in range(size)
        )
        for client in self._clients:
            self._queue.put_nowait(client)
        self._closed = False

    @property
    def connect_count(self) -> int:
        return sum(client.connect_count for client in self._clients)

    @property
    def size(self) -> int:
        return len(self._clients)

    async def _acquire(self) -> _PersistentClient:
        if self._closed:
            raise RuntimeError(f"MCP client pool is closed: {self.name}")
        started = time.monotonic()
        client = await self._queue.get()
        span = trace.get_current_span()
        span.set_attribute("mcp.backend.pool", self.name)
        span.set_attribute("mcp.backend.pool_size", self.size)
        span.set_attribute("mcp.backend.pool_wait_ms", (time.monotonic() - started) * 1000)
        return client

    def _release(self, client: _PersistentClient) -> None:
        if not self._closed:
            self._queue.put_nowait(client)

    async def call_tool(
        self,
        name: str,
        arguments: JsonObject | None = None,
        *,
        timeout_seconds: float | None = None,
    ) -> CallToolResult:
        if timeout_seconds is not None and timeout_seconds < 0:
            raise ValueError("MCP call timeout must be nonnegative")
        lease = await self._acquire()
        connected = False
        try:
            client = await lease.ensure_connected()
            connected = True
            if timeout_seconds is None:
                return await client.call_tool(name, arguments or {})
            # FastMCP normalizes zero to None, which otherwise inherits the client's
            # finite default. Infinity explicitly disables only this call deadline.
            async with asyncio.timeout(timeout_seconds if timeout_seconds > 0 else None):
                return await client.call_tool(
                    name,
                    arguments or {},
                    timeout=timeout_seconds if timeout_seconds > 0 else float("inf"),
                )
        except ToolError:
            # FastMCP raises ToolError for a completed isError tool response.
            if not connected or not self._preserve_tool_errors:
                await lease.reset()
            raise
        except MCPError as exc:
            # Only an explicitly permitted, completed remote rejection may
            # preserve a stateful consumer's lease. Never preserve a failed
            # connection, timeout, cancellation or unclassified error.
            if not connected or exc.error.code not in self._preserve_session_error_codes:
                await lease.reset()
            raise
        except BaseException:
            await lease.reset()
            raise
        finally:
            self._release(lease)

    async def list_tools(self, *, timeout_seconds: float | None = None) -> list[Tool]:
        lease = await self._acquire()
        try:
            client = await lease.ensure_connected()
            if timeout_seconds is None:
                return list(await client.list_tools())
            async with asyncio.timeout(max(1.0, timeout_seconds)):
                return list(await client.list_tools())
        except BaseException:
            await lease.reset()
            raise
        finally:
            self._release(lease)

    async def close(self) -> None:
        if self._closed:
            return
        clients = [await self._queue.get() for _ in self._clients]
        self._closed = True
        await asyncio.gather(*(client.close() for client in clients), return_exceptions=True)
