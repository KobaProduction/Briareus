"""Persistent native analysis engine and external MCP tool forwarding."""

import asyncio
import logging
import os
from collections.abc import Sequence
from pathlib import Path

from briareus_json_values import JsonObject
from briareus_mcp_client.mcp_client_pool import PersistentMcpClientPool
from briareus_mcp_client.provider_tools import forwarded_tool
from briareus_server_mount import configured_mount_root
from fastmcp import Client
from fastmcp.client.client import CallToolResult
from fastmcp.client.transports import StdioTransport
from fastmcp.exceptions import ToolError
from fastmcp.server.providers import Provider
from fastmcp.tools import Tool
from mcp import MCPError

_CHECKPOINT_HANDOFF = -32071
_CHECKPOINT_HANDOFF_MESSAGE = "Verified checkpoint handoff; open not executed"


def engine_client() -> Client[StdioTransport]:
    env = {
        "PATH": os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin"),
        "HOME": "/home/briareus",
        "R2_NOPLUGINS": "0",
    }
    mount_root = str(configured_mount_root())
    args: list[str] = []
    state = os.environ.get("BRIAREUS_RADARE2_STATE_DIR")
    if state:
        directory = Path(state)
        if not directory.is_absolute() or directory.is_symlink() or not directory.is_dir():
            raise RuntimeError("The configured native analysis state directory is unavailable")
        info = directory.stat()
        if info.st_uid != os.getuid() or info.st_mode & 0o777 != 0o700:
            raise RuntimeError("The native analysis state directory must be private")
        env["R2MCP_CHECKPOINT_DIR"] = str(directory)
        args = ["-s", mount_root]
    return Client(
        StdioTransport(command="r2mcp", args=args, cwd=mount_root, env=env),
        timeout=300,
    )


class Radare2Provider(Provider):
    def __init__(self) -> None:
        super().__init__()
        self.pool = PersistentMcpClientPool(
            engine_client,
            name="radare2-engine",
            size=1,
            preserve_session_error_codes=frozenset({-32602, -32611}),
            preserve_tool_errors=True,
        )
        self.catalog: list[Tool] | None = None
        self._checkpoint_enabled = bool(os.environ.get("BRIAREUS_RADARE2_STATE_DIR"))
        self._selection_lock = asyncio.Lock()
        self._decompiler: str | None = None

    @staticmethod
    def _text(result: CallToolResult) -> str:
        return "\n".join(item.text for item in result.content if item.type == "text")

    async def _invoke(self, name: str, arguments: JsonObject) -> CallToolResult:
        try:
            return await self.pool.call_tool(name, arguments)
        except MCPError as exc:
            # This specific native status certifies that the old checkpoint
            # was committed and the requested open has NOT been executed.
            # The pool has discarded the old worker. Never retry a timeout,
            # transport failure, or an arbitrary tool error.
            if (
                self._checkpoint_enabled
                and name == "open_file"
                and exc.error.code == _CHECKPOINT_HANDOFF
                and exc.error.message == _CHECKPOINT_HANDOFF_MESSAGE
            ):
                return await self.pool.call_tool(name, arguments)
            raise

    async def _restore_selection(
        self, name: str, arguments: JsonObject, result: CallToolResult
    ) -> None:
        if not self._checkpoint_enabled:
            return
        text = self._text(result)
        if name == "use_decompiler" and text.strip() == "ok":
            selector = arguments.get("name")
            if isinstance(selector, str):
                self._decompiler = selector
        elif (
            name == "open_file"
            and self._decompiler is not None
            and text.startswith(("File opened successfully.", "File already opened"))
        ):
            selected = await self.pool.call_tool("use_decompiler", {"name": self._decompiler})
            if self._text(selected).strip() != "ok":
                raise ToolError("Program opened, but decompiler selection failed")

    async def _call_engine_tool(self, name: str, arguments: JsonObject) -> CallToolResult:
        async with self._selection_lock:
            try:
                result = await self._invoke(name, arguments)
                await self._restore_selection(name, arguments, result)
                return result
            except MCPError as exc:
                if name == "list_files" and exc.error.code == -32611:
                    raise ToolError(
                        "Use the open_file method before calling any other method",
                        log_level=logging.WARNING,
                    ) from exc
                raise

    async def _list_tools(self) -> Sequence[Tool]:
        if self.catalog is None:
            tools = await self.pool.list_tools(timeout_seconds=60)
            self.catalog = [forwarded_tool(tool, self._call_engine_tool) for tool in tools]
        return self.catalog
