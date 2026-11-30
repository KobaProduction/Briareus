from __future__ import annotations

import asyncio
import unittest
from typing import cast
from unittest.mock import AsyncMock, MagicMock, patch

from briareus_playwright.browser import BrowserError, BrowserManager
from briareus_playwright.developer_sync import DeveloperSyncResult
from briareus_playwright.operator import _OperatorSession, browser_operator_websocket
from briareus_playwright.operator_protocol import AccessCommand, MouseCommand, parse_command
from briareus_playwright.operator_stream import _FrameQueue, stream_operator_page
from playwright.async_api import CDPSession
from starlette.websockets import WebSocket, WebSocketDisconnect


class OperatorProtocolContracts(unittest.TestCase):
    def test_commands_are_discriminated_and_permissions_require_booleans(self) -> None:
        self.assertIsInstance(parse_command('{"type":"mouse","x":12,"y":3}'), MouseCommand)
        dragged = parse_command('{"type":"mouse","event":"mouseMoved","buttons":1}')
        self.assertIsInstance(dragged, MouseCommand)
        assert isinstance(dragged, MouseCommand)
        self.assertEqual(dragged.buttons, 1)
        with self.assertRaises(ValueError):
            parse_command('{"type":"mouse","event":"mousePressed","buttons":32}')
        self.assertIsInstance(
            parse_command('{"type":"set_agent_access","allowed":false}'), AccessCommand
        )
        for allowed in ('"false"', "0", "null"):
            with self.subTest(allowed=allowed), self.assertRaises(ValueError):
                parse_command('{"type":"set_agent_access","allowed":' + allowed + "}")
        self.assertIsNone(parse_command('{"type":"future_command"}'))
        self.assertIsNone(parse_command("[]"))
        with self.assertRaisesRegex(ValueError, "invalid JSON"):
            parse_command("{")

    def test_developer_result_preserves_extension_flags_and_failure_details(self) -> None:
        result = DeveloperSyncResult.model_validate(
            {
                "inDeveloperMode": False,
                "eligibleExtensionIds": ["first", "second"],
                "extensions": [
                    {"id": "first", "userScriptsAccess": False, "ok": True},
                    {"id": "second", "userScriptsAccess": False, "ok": False, "error": "denied"},
                ],
            }
        )
        self.assertEqual(result.failure_details(), "second: denied")
        self.assertEqual(
            result.response(False)["extensions"],
            [
                {"id": "first", "userScriptsAccess": False, "ok": True},
                {"id": "second", "userScriptsAccess": False, "ok": False, "error": "denied"},
            ],
        )


class OperatorLifecycleContracts(unittest.IsolatedAsyncioTestCase):
    async def test_navigation_ack_follows_finished_navigation_and_identifies_request(self) -> None:
        browser = MagicMock(spec=BrowserManager)
        browser.operator_navigate = AsyncMock(return_value={
            "page_id": "stable-target", "url": "https://redirect.example/result"
        })
        browser.operator_state = AsyncMock(return_value={"selected_page_id": "stable-target"})
        websocket = MagicMock(spec=WebSocket)
        websocket.send_json = AsyncMock()
        session = _OperatorSession(
            websocket, cast(BrowserManager, browser), "owner", "stable-target"
        )
        command = parse_command(
            '{"type":"navigate","url":"https://redirect.example",'
            '"request_id":"navigation-42"}'
        )
        assert command is not None
        with patch.object(session, "start_stream"):
            await session.dispatch(command)
        browser.operator_navigate.assert_awaited_once_with(
            "owner", "stable-target", "https://redirect.example"
        )
        self.assertEqual(websocket.send_json.await_count, 2)
        self.assertEqual(websocket.send_json.await_args_list[0].args[0], {
            "type": "navigation_complete", "request_id": "navigation-42",
            "page_id": "stable-target", "url": "https://redirect.example/result",
        })
        self.assertEqual(websocket.send_json.await_args_list[1].args[0]["type"], "state")

    async def test_navigation_failure_correlates_error_without_losing_legacy_contract(self) -> None:
        browser = MagicMock(spec=BrowserManager)
        websocket = MagicMock(spec=WebSocket)
        websocket.send_json = AsyncMock()
        session = _OperatorSession(websocket, cast(BrowserManager, browser), "owner", "page")
        command = parse_command(
            '{"type":"navigate","url":"https://unavailable.example",'
            '"request_id":"navigation-7"}'
        )
        assert command is not None
        await session.send_error(BrowserError("navigation timed out"), command)
        websocket.send_json.assert_awaited_once_with({
            "type": "error", "message": "navigation timed out", "request_id": "navigation-7"
        })
        legacy = parse_command('{"type":"navigate","url":"https://example.test"}')
        assert legacy is not None
        websocket.send_json.reset_mock()
        await session.send_error(BrowserError("navigation timed out"), legacy)
        websocket.send_json.assert_awaited_once_with({
            "type": "error", "message": "navigation timed out"
        })

    async def test_clipboard_is_only_returned_to_requesting_active_operator(self) -> None:
        browser = MagicMock(spec=BrowserManager)
        browser.operator_read_selection = AsyncMock(return_value="selected text")
        websocket = MagicMock(spec=WebSocket)
        websocket.send_json = AsyncMock()
        session = _OperatorSession(websocket, cast(BrowserManager, browser), "owner", "active")
        command = parse_command('{"type":"clipboard_read","page_id":"other","request_id":"a"}')
        assert command is not None
        with self.assertRaises(BrowserError):
            await session.dispatch(command)
        browser.operator_read_selection.assert_not_awaited()
        command = parse_command('{"type":"clipboard_read","page_id":"active","request_id":"b"}')
        assert command is not None
        await session.dispatch(command)
        browser.operator_read_selection.assert_awaited_once_with("owner", "active")
        websocket.send_json.assert_awaited_once_with({
            "type": "clipboard", "request_id": "b", "page_id": "active", "text": "selected text",
        })

    async def test_runtime_page_change_rebinds_stream_after_restart_or_external_close(self) -> None:
        browser = MagicMock(spec=BrowserManager)
        browser.operator_state = AsyncMock(return_value={"selected_page_id": "new"})
        websocket = MagicMock(spec=WebSocket)
        websocket.send_json = AsyncMock()
        session = _OperatorSession(websocket, cast(BrowserManager, browser), "owner", "old")
        with (
            patch.object(session, "stop_stream", new_callable=AsyncMock) as stop,
            patch.object(session, "start_stream") as start,
        ):
            await session.send_state()
        self.assertEqual(session.selected_page_id, "new")
        stop.assert_awaited_once()
        start.assert_called_once()

    async def test_closing_background_tab_preserves_active_stream_and_selection(self) -> None:
        browser = MagicMock(spec=BrowserManager)
        browser.operator_close_page = AsyncMock()
        browser.operator_state = AsyncMock(return_value={"selected_page_id": "active"})
        websocket = MagicMock(spec=WebSocket)
        websocket.send_json = AsyncMock()
        session = _OperatorSession(websocket, cast(BrowserManager, browser), "owner", "active")
        command = parse_command('{"type":"close_page","page_id":"background"}')
        assert command is not None
        with patch.object(session, "stop_stream", new_callable=AsyncMock) as stop:
            await session.dispatch(command)
        browser.operator_close_page.assert_awaited_once_with("owner", "background")
        browser.operator_select_page.assert_not_called()
        stop.assert_not_called()
        self.assertEqual(session.selected_page_id, "active")
        websocket.send_json.assert_awaited_once_with(
            {"selected_page_id": "active", "type": "state"}
        )

    async def test_restore_result_and_error_are_correlated_to_request(self) -> None:
        browser = MagicMock(spec=BrowserManager)
        browser.operator_reopen_closed_page = AsyncMock(return_value={"page_id": "restored"})
        browser.operator_select_page = AsyncMock()
        browser.operator_state = AsyncMock(return_value={"selected_page_id": "restored"})
        websocket = MagicMock(spec=WebSocket)
        websocket.send_json = AsyncMock()
        session = _OperatorSession(websocket, cast(BrowserManager, browser), "owner", "active")
        command = parse_command('{"type":"reopen_closed_page","request_id":"restore-1"}')
        assert command is not None
        with patch.object(session, "start_stream"):
            await session.dispatch(command)
        websocket.send_json.assert_awaited_once_with({
            "selected_page_id": "restored", "type": "state", "request_id": "restore-1"
        })
        websocket.send_json.reset_mock()
        await session.send_error(BrowserError("fixture failure"), command)
        websocket.send_json.assert_awaited_once_with({
            "type": "error", "message": "fixture failure", "request_id": "restore-1"
        })

    async def test_ten_addressed_closes_preserve_active_selection(self) -> None:
        browser = MagicMock(spec=BrowserManager)
        browser.operator_close_page = AsyncMock()
        browser.operator_state = AsyncMock(return_value={"selected_page_id": "active"})
        websocket = MagicMock(spec=WebSocket)
        websocket.send_json = AsyncMock()
        session = _OperatorSession(websocket, cast(BrowserManager, browser), "owner", "active")
        with (
            patch.object(session, "stop_stream", new_callable=AsyncMock) as stop,
            patch.object(session, "start_stream"),
        ):
            for index in range(10):
                command = parse_command(f'{{"type":"close_page","page_id":"background-{index}"}}')
                assert command is not None
                await session.dispatch(command)
        self.assertEqual([call.args for call in browser.operator_close_page.await_args_list],
                         [("owner", f"background-{index}") for index in range(10)])
        stop.assert_not_called()
        browser.operator_select_page.assert_not_called()
        self.assertEqual(session.selected_page_id, "active")

    async def test_stream_shutdown_does_not_wait_forever_for_unresponsive_renderer(self) -> None:
        started = asyncio.Event()
        blocked = asyncio.Event()
        session = MagicMock(spec=CDPSession)

        async def send(method: str, _arguments: object) -> object:
            if method == "Page.startScreencast":
                started.set()
                return {}
            await blocked.wait()
            return {}

        async def detach() -> None:
            await blocked.wait()

        session.send = AsyncMock(side_effect=send)
        session.detach = AsyncMock(side_effect=detach)
        browser = MagicMock(spec=BrowserManager)
        browser.operator_cdp_session = AsyncMock(return_value=(MagicMock(), session))
        browser.viewport_width, browser.viewport_height = 1280, 720
        task = asyncio.create_task(stream_operator_page(
            MagicMock(spec=WebSocket), cast(BrowserManager, browser), "owner", "page"
        ))
        await asyncio.wait_for(started.wait(), 2)
        task.cancel()
        results = await asyncio.wait_for(asyncio.gather(task, return_exceptions=True), 3)
        self.assertIsInstance(results[0], asyncio.CancelledError)

    async def test_input_cannot_escape_selected_page(self) -> None:
        browser = MagicMock(spec=BrowserManager)
        session = _OperatorSession(MagicMock(), cast(BrowserManager, browser), "owner", "active")
        command = parse_command('{"type":"key","page_id":"another","key":"Enter"}')
        assert command is not None
        with self.assertRaisesRegex(BrowserError, "target is not active"):
            await session.dispatch(command)
        browser.operator_key.assert_not_called()
        self.assertEqual(session.input_page_id(""), "active")

    async def test_every_frame_is_acknowledged_while_backpressure_drops_old_frames(self) -> None:
        cdp = MagicMock(spec=CDPSession)
        cdp.send = AsyncMock()
        queue = _FrameQueue(cast(CDPSession, cdp))
        for index in range(5):
            queue.receive(
                {"sessionId": index, "data": str(index), "metadata": {"timestamp": index}}
            )
        await asyncio.sleep(0)
        self.assertEqual(cdp.send.await_count, 5)
        self.assertEqual((await queue.frames.get()).data, "3")
        self.assertEqual((await queue.frames.get()).data, "4")
        self.assertTrue(queue.frames.empty())

    async def test_release_always_stops_stream_and_releases_owner(self) -> None:
        websocket = MagicMock(spec=WebSocket)
        websocket.headers = {"authorization": "Bearer secret"}
        websocket.accept = AsyncMock()
        websocket.close = AsyncMock()
        websocket.send_json = AsyncMock()
        websocket.receive_text = AsyncMock(return_value='{"type":"release"}')
        browser = MagicMock(spec=BrowserManager)
        browser.operator_acquire = AsyncMock(return_value={"owner_token": "owner"})
        browser.operator_state = AsyncMock(return_value={"selected_page_id": ""})
        browser.operator_release = AsyncMock()
        await browser_operator_websocket(
            cast(WebSocket, websocket),
            browser=cast(BrowserManager, browser),
            service_token="secret",
        )
        browser.operator_release.assert_awaited_once_with("owner")
        websocket.close.assert_awaited_once()

    async def test_peer_disconnect_during_final_close_still_releases_operator(self) -> None:
        websocket = MagicMock(spec=WebSocket)
        websocket.headers = {"authorization": "Bearer secret"}
        websocket.accept = AsyncMock()
        websocket.close = AsyncMock(side_effect=WebSocketDisconnect(1006))
        websocket.send_json = AsyncMock()
        websocket.receive_text = AsyncMock(side_effect=WebSocketDisconnect(1006))
        browser = MagicMock(spec=BrowserManager)
        browser.operator_acquire = AsyncMock(return_value={"owner_token": "owner"})
        browser.operator_state = AsyncMock(return_value={"selected_page_id": ""})
        browser.operator_release = AsyncMock()
        await browser_operator_websocket(
            cast(WebSocket, websocket),
            browser=cast(BrowserManager, browser),
            service_token="secret",
        )
        browser.operator_release.assert_awaited_once_with("owner")
        websocket.close.assert_awaited_once()

    async def test_invalid_token_does_not_acquire_browser_owner(self) -> None:
        websocket = MagicMock(spec=WebSocket)
        websocket.headers = {"authorization": "Bearer wrong"}
        websocket.close = AsyncMock()
        browser = MagicMock(spec=BrowserManager)
        await browser_operator_websocket(
            cast(WebSocket, websocket),
            browser=cast(BrowserManager, browser),
            service_token="secret",
        )
        browser.operator_acquire.assert_not_called()
        websocket.close.assert_awaited_once_with(code=4401)
