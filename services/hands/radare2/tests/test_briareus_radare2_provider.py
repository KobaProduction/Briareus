from __future__ import annotations

import logging
import unittest
from unittest.mock import AsyncMock, call

from briareus_hand_runtime.tool_observability import management_audit_enabled
from briareus_radare2.provider import Radare2Provider
from fastmcp import Client, FastMCP
from fastmcp.client.client import CallToolResult
from fastmcp.exceptions import ToolError
from mcp import MCPError
from mcp.types import TextContent
from mcp.types import Tool as McpTool


class Radare2ErrorClassificationTests(unittest.IsolatedAsyncioTestCase):
    def test_forwarding_audits_once_at_public_proxy(self) -> None:
        self.assertFalse(management_audit_enabled("radare2", "analysis"))
        self.assertTrue(management_audit_enabled("analysis", ""))

    async def asyncSetUp(self) -> None:
        self.provider = Radare2Provider()

    async def asyncTearDown(self) -> None:
        await self.provider.pool.close()

    async def test_native_no_open_file_is_a_caller_rejection(self) -> None:
        self.provider.pool.call_tool = AsyncMock(side_effect=MCPError(-32611, "-32611"))
        with self.assertRaises(ToolError) as raised:
            await self.provider._call_engine_tool("list_files", {"path": "/workspace"})
        self.assertEqual(raised.exception.log_level, logging.WARNING)
        self.assertEqual(
            str(raised.exception),
            "Use the open_file method before calling any other method",
        )
        self.provider.pool.call_tool.assert_awaited_once_with("list_files", {"path": "/workspace"})

    async def test_native_other_codes_or_tools_remain_failures(self) -> None:
        for tool, code in (("list_files", -32001), ("open_file", -32611)):
            with self.subTest(tool=tool, code=code):
                error = MCPError(code, f"backend failure {code}")
                self.provider.pool.call_tool = AsyncMock(side_effect=error)
                with self.assertRaises(MCPError) as raised:
                    await self.provider._call_engine_tool(tool, {})
                self.assertIs(raised.exception, error)

    async def test_native_transport_failure_remains_a_failure(self) -> None:
        error = TimeoutError("engine did not respond")
        self.provider.pool.call_tool = AsyncMock(side_effect=error)
        with self.assertRaises(TimeoutError) as raised:
            await self.provider._call_engine_tool("list_files", {})
        self.assertIs(raised.exception, error)

    async def test_native_mcp_call_logs_warning_and_preserves_tool_error(self) -> None:
        tool = McpTool(
            name="list_files",
            description="List the selected file's directory",
            inputSchema={
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"],
            },
        )
        self.provider.pool.list_tools = AsyncMock(return_value=[tool])
        self.provider.pool.call_tool = AsyncMock(side_effect=MCPError(-32611, "-32611"))
        mcp: FastMCP[None] = FastMCP("test-radare2")
        mcp.add_provider(self.provider)
        async with Client(mcp) as client:
            with self.assertLogs("fastmcp.server.server", level="WARNING") as logged:
                response = await client.call_tool_mcp("list_files", {"path": "/workspace"})
        self.assertTrue(response.is_error)
        self.assertIn("Use the open_file method", str(response.content))
        self.assertEqual([entry.levelno for entry in logged.records], [logging.WARNING])

    async def test_checkpoint_handoff_replays_only_unexecuted_open(self) -> None:
        self.provider._checkpoint_enabled = True
        self.provider._decompiler = "ghidra"
        opened = CallToolResult(
            content=[TextContent(type="text", text="File opened successfully.")],
            structured_content=None,
            meta=None,
        )
        selected = CallToolResult(
            content=[TextContent(type="text", text="ok")], structured_content=None, meta=None
        )
        handoff = MCPError(-32071, "Verified checkpoint handoff; open not executed")
        self.provider.pool.call_tool = AsyncMock(side_effect=[handoff, opened, selected])
        arguments = {"file_path": "/workspace/test.bin"}
        result = await self.provider._call_engine_tool("open_file", arguments)
        self.assertIs(result, opened)
        self.assertEqual(
            self.provider.pool.call_tool.await_args_list,
            [
                call("open_file", arguments),
                call("open_file", arguments),
                call("use_decompiler", {"name": "ghidra"}),
            ],
        )

    async def test_checkpoint_handoff_never_replays_other_failures(self) -> None:
        self.provider._checkpoint_enabled = True
        for name, error in (
            ("open_file", MCPError(-32071, "Unexpected handoff")),
            ("open_file", TimeoutError("engine timed out")),
            ("set_comment", MCPError(-32071, "Verified checkpoint handoff; open not executed")),
        ):
            with self.subTest(tool=name, error=error):
                self.provider.pool.call_tool = AsyncMock(side_effect=error)
                with self.assertRaises(type(error)):
                    await self.provider._call_engine_tool(name, {})
                self.provider.pool.call_tool.assert_awaited_once_with(name, {})

    async def test_checkpoint_handoff_has_one_attempt_after_rotation(self) -> None:
        self.provider._checkpoint_enabled = True
        handoff = MCPError(-32071, "Verified checkpoint handoff; open not executed")
        self.provider.pool.call_tool = AsyncMock(side_effect=[handoff, handoff])
        with self.assertRaises(MCPError):
            await self.provider._call_engine_tool("open_file", {})
        self.assertEqual(self.provider.pool.call_tool.await_count, 2)
