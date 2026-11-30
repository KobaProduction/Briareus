from __future__ import annotations

import asyncio
import contextlib
import json
import logging
import shutil
import uuid
from collections.abc import AsyncIterator, Callable, Coroutine
from contextlib import asynccontextmanager
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Literal, cast
from urllib.parse import urlsplit

if TYPE_CHECKING:
    from playwright.async_api import Browser, BrowserContext, CDPSession, Locator, Page, Playwright
    from playwright.async_api._context_manager import PlaywrightContextManager

import anyio
import httpx
from briareus_json_values import JsonObject, JsonValue
from briareus_workspace.workspace_store import WorkspaceFileStore
from fastmcp.exceptions import ToolError
from playwright.async_api import TimeoutError as PlaywrightTimeoutError
from pydantic import ValidationError

from briareus_playwright.browser_extensions import BrowserExtensionRegistry

from .browser_control import BrowserControlClient
from .developer_sync import DEVELOPER_SYNC_SCRIPT, DeveloperSyncResult
from .downloads import BrowserDownloadError, BrowserDownloadStore
from .operator_clipboard import read_selection
from .tab_activity import TabActivity, TabPolicy, page_interaction

_PAGE_TITLE_TIMEOUT_SECONDS = 2.0


class BrowserError(RuntimeError):
    """Browser operation failed."""


class BrowserRequestError(BrowserError, ToolError):
    """Rejected caller input; preserve tool failure without a service ERROR alert."""

    def __init__(self, message: str) -> None:
        ToolError.__init__(self, message, log_level=logging.WARNING)


class BrowserStaleStateError(BrowserError, ToolError):
    """Expected stale page/reference: return a tool error without an ERROR alert."""

    def __init__(self, message: str) -> None:
        ToolError.__init__(self, message, log_level=logging.INFO)


class BrowserTabLimitError(BrowserError):
    code = "browser_tab_limit"

    def __init__(self, limit: int) -> None:
        self.limit = limit
        super().__init__(f"browser tab limit reached ({limit}); close a tab first")


@dataclass(frozen=True)
class ClosedTab:
    url: str
    label: str
    agent_access: bool


class BrowserManager:
    def __init__(
        self,
        *,
        workspace: WorkspaceFileStore,
        cdp_url: str,
        control_url: str,
        control_token: str,
        profile_dir: Path,
        executable_path: str,
        headless: bool,
        timeout_ms: int,
        viewport_width: int,
        viewport_height: int,
        screen_width: int | None = None,
        screen_height: int | None = None,
        max_snapshot_text_chars: int,
        max_snapshot_elements: int,
        locale: str = "ru-RU",
        accept_language: str = "ru-RU,ru,en-US,en",
        display: str = ":99",
        color_depth: int = 24,
        xvfb_enabled: bool = True,
        timezone: str = "UTC",
        posix_locale: str = "ru_RU.UTF-8",
        chromium_args: tuple[str, ...] = (),
        prepare_launch: Callable[[], object] | None = None,
        cdp_connect_timeout_ms: int = 20_000,
        developer_sync_timeout_ms: int = 7_500,
        startup_timeout_ms: int = 45_000,
        idle_reconnect_backoff_seconds: float = 60.0,
        click_timeout_ms: int | None = None,
    ) -> None:
        self.cdp_url = cdp_url.rstrip("/")
        self._control = BrowserControlClient(
            control_url, control_token, prepare_launch=prepare_launch
        )
        self.workspace = workspace
        self._downloads = BrowserDownloadStore(workspace)
        self.profile_dir = profile_dir.resolve(strict=False)
        self.executable_path = executable_path
        self.headless = headless
        self.timeout_ms, self.click_timeout_ms = (
            timeout_ms,
            timeout_ms if click_timeout_ms is None else click_timeout_ms,
        )
        self.cdp_connect_timeout_ms, self.developer_sync_timeout_ms = (
            cdp_connect_timeout_ms,
            developer_sync_timeout_ms,
        )
        self.startup_timeout_ms, self.idle_reconnect_backoff_seconds = (
            startup_timeout_ms,
            idle_reconnect_backoff_seconds,
        )
        self._next_idle_reconnect_at = 0.0
        self.viewport_width = viewport_width
        self.viewport_height = viewport_height
        self.screen_width = screen_width or viewport_width
        self.screen_height = screen_height or viewport_height
        self.locale = locale.strip()
        self.accept_language = accept_language.strip()
        self.display = display.strip()
        self.color_depth = color_depth
        self.xvfb_enabled = xvfb_enabled
        self.timezone = timezone.strip() or "UTC"
        self.posix_locale = posix_locale.strip()
        self.chromium_args = tuple(arg.strip() for arg in chromium_args if arg.strip())
        self.max_snapshot_text_chars = max_snapshot_text_chars
        self.max_snapshot_elements = max_snapshot_elements
        self._init_driver_lifecycle()
        self._init_tab_management()
        self._pages: dict[str, Page] = {}
        self._page_ids: dict[int, str] = {}
        self._start_lock = asyncio.Lock()
        self._reset_lock = asyncio.Lock()
        self._operator_lock = asyncio.Lock()
        self._operator_pages: dict[str, str] = {}
        self._operator_pointer_sessions: dict[str, tuple[str, CDPSession]] = {}
        self._policy_lock = asyncio.Lock()
        self._policy_path = self.profile_dir / "koba-browser-policy.json"
        self._agent_access_enabled = True
        self._developer_access_enabled = False
        self._color_scheme: Literal["system", "light", "dark"] = "dark"
        self._managed_user_scripts_extension_ids: set[str] = set()
        self._user_scripts_sync_error = ""
        self._extension_registry = BrowserExtensionRegistry(
            self.profile_dir.parent / "dev-extensions.json",
            self.workspace.root,
        )
        self._page_labels: dict[str, str] = {}
        self._page_agent_access: dict[str, bool] = {}
        self._blocked_target_ids: set[str] = set()
        self._closed_pages: list[ClosedTab] = []
        self._closed_tabs_lock = asyncio.Lock()
        self._load_policy()

    def _init_driver_lifecycle(self) -> None:
        self._playwright: Playwright | None = None
        self._driver_start_task: asyncio.Task[Playwright] | None = None
        self._driver_start_owner: PlaywrightContextManager | None = None
        self._driver_stop_task: asyncio.Task[None] | None = None
        self._connect_task: asyncio.Task[BrowserContext] | None = None
        self._browser: Browser | None = None
        self._manually_stopped = False
        self._context: BrowserContext | None = None

    def _init_tab_management(self) -> None:
        self._tab_policy = TabPolicy()
        self._tab_activity = TabActivity()
        self._tab_lock = asyncio.Lock()
        self._page_tasks: set[asyncio.Task[None]] = set()
        self._page_titles: dict[str, str] = {}
        self._title_refreshing: set[str] = set()
        self._title_refreshed_at: dict[str, float] = {}
        self._title_semaphore = asyncio.Semaphore(4)

    def _load_policy(self) -> None:
        try:
            payload = json.loads(self._policy_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            return
        if not isinstance(payload, dict):
            return
        if isinstance(payload.get("agent_access_enabled"), bool):
            self._agent_access_enabled = payload["agent_access_enabled"]
        if isinstance(payload.get("developer_access_enabled"), bool):
            self._developer_access_enabled = payload["developer_access_enabled"]
        try:
            self._tab_policy = TabPolicy.model_validate(payload.get("tab_policy", {}))
        except ValidationError:
            self._tab_policy = TabPolicy()
        targets = payload.get("blocked_target_ids", [])
        if isinstance(targets, list):
            self._blocked_target_ids = {item for item in targets if isinstance(item, str)}
        color_scheme = payload.get("color_scheme")
        if color_scheme in {"system", "light", "dark"}:
            self._color_scheme = cast(Literal["system", "light", "dark"], color_scheme)

    def _persist_policy(self) -> None:
        self.profile_dir.mkdir(parents=True, exist_ok=True)
        temporary = self._policy_path.with_suffix(".tmp")
        temporary.write_text(
            json.dumps(
                {
                    "agent_access_enabled": self._agent_access_enabled,
                    "developer_access_enabled": self._developer_access_enabled,
                    "color_scheme": self._color_scheme,
                    "blocked_target_ids": sorted(self._blocked_target_ids),
                    "tab_policy": self._tab_policy.model_dump(mode="json"),
                },
                separators=(",", ":"),
                sort_keys=True,
            ),
            encoding="utf-8",
        )
        temporary.replace(self._policy_path)

    @property
    def developer_access_enabled(self) -> bool:
        return self._developer_access_enabled

    @property
    def developer_access_effective(self) -> bool:
        return self._agent_access_enabled and self._developer_access_enabled

    def require_developer_access(self) -> None:
        if not self._agent_access_enabled:
            raise BrowserError("browser agent access is disabled by operator")
        if not self._developer_access_enabled:
            raise BrowserError(
                "browser developer access is disabled by operator; "
                "use browser_status to inspect the current access mode"
            )

    def _require_operator(self, owner_token: str) -> None:
        if not owner_token or owner_token not in self._operator_pages:
            raise BrowserError("browser operator session is not active")

    def _agent_access_allowed(self, page_id: str = "") -> bool:
        if not self._agent_access_enabled:
            return False
        return not (page_id and not self._page_agent_access.get(page_id, True))

    def _require_agent_access(self, page_id: str = "") -> None:
        if not self._agent_access_enabled:
            raise BrowserError("browser agent access is disabled by operator")
        if page_id and not self._page_agent_access.get(page_id, True):
            raise BrowserError(f"browser page is locked by operator: {page_id}")

    async def _cdp_reachable(self) -> bool:
        try:
            async with httpx.AsyncClient(timeout=2) as client:
                response = await client.get(f"{self.cdp_url}/json/version")
                return response.status_code == 200
        except httpx.RequestError:
            return False

    async def _context_usable(self) -> bool:
        browser = self._browser
        context = self._context
        if browser is None or context is None or not browser.is_connected():
            return False
        try:
            await asyncio.wait_for(context.cookies(), timeout=2.0)
        except Exception:
            return False
        return True

    async def _start_locked(self) -> None:
        if self._context is not None:
            return
        state = await self._control.command("state")
        if state.manually_stopped:
            self._manually_stopped = True
            raise BrowserError("Chromium was explicitly stopped; call browser_restart")
        from playwright.async_api import async_playwright

        # A cancelled MCP request must not abandon the subprocess created by start().
        self._driver_start_owner = async_playwright()
        self._driver_start_task = asyncio.create_task(
            self._driver_start_owner.start(), name="browser-driver-start"
        )
        playwright = await asyncio.shield(self._driver_start_task)
        self._playwright = playwright
        self._driver_start_task = None
        self._driver_start_owner = None
        browser = await playwright.chromium.connect_over_cdp(
            self.cdp_url, timeout=self.cdp_connect_timeout_ms
        )
        if not browser.contexts:
            raise BrowserError("Chromium exposed no persistent context")
        context = browser.contexts[0]
        context.set_default_timeout(self.timeout_ms)
        context.set_default_navigation_timeout(self.timeout_ms)
        self._browser = browser
        self._context = context
        for page in context.pages:
            await self._register_page(page)
            await self._apply_color_scheme(page)
        try:
            # Chrome extension APIs can hold a pending promise indefinitely.
            # Their synchronization must never block the entire browser Hand.
            await asyncio.wait_for(
                self._set_chromium_developer_state(self._developer_access_enabled, context=context),
                timeout=self.developer_sync_timeout_ms / 1000,
            )
        except TimeoutError:
            self._user_scripts_sync_error = "Chromium developer-mode synchronization timed out"
            logging.getLogger(__name__).warning(self._user_scripts_sync_error)
        except BrowserError as exc:
            self._user_scripts_sync_error = str(exc)
        else:
            self._user_scripts_sync_error = ""
        context.on("page", self._on_context_page)
        # Successful foreground reconnect ends a pending background retry delay.
        self._next_idle_reconnect_at = 0.0

    async def _ensure_started(self) -> BrowserContext:
        if self._manually_stopped:
            raise BrowserError("browser was hard-stopped; call browser_restart to start it")
        task = self._connect_task
        if task is not None and not task.done():
            return await asyncio.shield(task)
        if (
            not self._start_lock.locked()
            and await self._context_usable()
            and not self._start_lock.locked()
            and self._context is not None
        ):
            return self._context
        # Recheck after the asynchronous health probe. All callers share the same
        # recovery task; cancellation of an individual waiter never cancels it.
        task = self._connect_task
        if task is None or task.done():
            task = asyncio.create_task(self._connect_runtime(), name="browser-reconnect")
            task.add_done_callback(self._connect_finished)
            self._connect_task = task
        return await asyncio.shield(task)

    def _connect_finished(self, task: asyncio.Task[BrowserContext]) -> None:
        if self._connect_task is task:
            self._connect_task = None
        if not task.cancelled():
            task.exception()

    async def _connect_runtime(self) -> BrowserContext:
        async with self._start_lock:
            if self._manually_stopped:
                raise BrowserError("browser was hard-stopped; call browser_restart to start it")
            if self._context is not None and await self._context_usable():
                return self._context
            if self._tab_activity.clock() < self._next_idle_reconnect_at:
                raise BrowserError("Chromium CDP unavailable; reconnect cooldown active")
            try:
                await self._stop_runtime(stop_display=False)
                await self._start_with_timeout()
                if self._context is None:
                    raise BrowserError("browser context is unavailable")
            except BaseException:
                self._next_idle_reconnect_at = (
                    self._tab_activity.clock() + self.idle_reconnect_backoff_seconds
                )
                raise
            return self._context

    async def _start_with_timeout(self) -> None:
        try:
            await asyncio.wait_for(self._start_locked(), timeout=self.startup_timeout_ms / 1000)
        except BaseException as exc:
            self._next_idle_reconnect_at = (
                self._tab_activity.clock() + self.idle_reconnect_backoff_seconds
            )
            # Discard a partially initialized CDP connection before retrying.
            # Cleanup may itself encounter an unresponsive remote transport.
            # FastMCP uses AnyIO cancellation scopes. Shield cleanup from the
            # caller's level cancellation as well as ordinary asyncio cancellation.
            with anyio.CancelScope(shield=True):
                try:
                    await asyncio.wait_for(self._stop_runtime(stop_display=False), timeout=5)
                except Exception:
                    logging.getLogger(__name__).warning(
                        "Browser startup cleanup failed", exc_info=True
                    )
            if isinstance(exc, TimeoutError):
                raise BrowserError(
                    f"Chromium CDP startup exceeded {self.startup_timeout_ms} ms"
                ) from exc
            raise

    async def _dispose_driver(
        self,
        playwright: Playwright | None,
        starting: asyncio.Task[Playwright] | None,
        owner: PlaywrightContextManager | None,
    ) -> None:
        if starting is not None:
            try:
                playwright = await starting
            except BaseException:
                # The context manager may already own a child even though start
                # never returned a Playwright handle. Attempt its own cleanup.
                if owner is None:
                    raise
                await owner.__aexit__()
                return
        if playwright is not None:
            await playwright.stop()

    async def _stop_runtime(self, *, stop_display: bool) -> None:
        # Keep ownership of the driver until disposal completes. Never spawn a
        # replacement while a previous driver is starting or failing to stop.
        if self._driver_stop_task is None and (
            self._playwright is not None or self._driver_start_task is not None
        ):
            self._driver_stop_task = asyncio.create_task(
                self._dispose_driver(
                    self._playwright, self._driver_start_task, self._driver_start_owner
                ),
                name="browser-driver-stop",
            )
            self._driver_stop_task.add_done_callback(
                lambda item: item.exception() if not item.cancelled() else None
            )
        pointer_sessions = self._operator_pointer_sessions
        self._operator_pointer_sessions = {}
        self._context = None
        self._browser = None
        self._playwright = None
        self._driver_start_task = None
        self._driver_start_owner = None
        self._tab_activity.last_used.clear()
        self._page_titles.clear()
        self._title_refreshing.clear()
        self._title_refreshed_at.clear()
        self._pages.clear()
        self._page_ids.clear()
        self._page_agent_access.clear()
        try:
            if stop_display:
                await self._control.command("stop")
            await self._downloads.disconnect()
            await self.stop_background_tasks()
            for _, session in pointer_sessions.values():
                with contextlib.suppress(Exception):
                    await asyncio.wait_for(session.detach(), timeout=0.5)
        finally:
            if self._driver_stop_task is not None:
                # A deadline/cancellation must not cancel disposal or discard its
                # handle. A failed disposal is fail-closed until the Hand restarts.
                await asyncio.wait_for(asyncio.shield(self._driver_stop_task), timeout=5)
                self._driver_stop_task = None

    async def shutdown(self) -> None:
        task = self._connect_task
        if task is not None and not task.done():
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
        async with self._start_lock:
            await self._stop_runtime(stop_display=False)

    async def restart(self) -> JsonObject:
        """Explicitly restart the independent Chromium owner, preserving its profile."""
        async with self._reset_lock, self._start_lock:
            await self._stop_runtime(stop_display=False)
            await self._control.command("restart")
            self._manually_stopped = False
            self._next_idle_reconnect_at = 0.0
            await self._start_with_timeout()
        return await self.status()

    async def hard_stop(self) -> JsonObject:
        """Explicitly stop Chromium through its private process owner."""
        async with self._reset_lock, self._start_lock:
            self._manually_stopped = True
            await self._stop_runtime(stop_display=True)
        return {"stopped": True, "profile_preserved": True}

    async def recover_if_broken(self) -> bool:
        if self._manually_stopped or await self._context_usable():
            return False
        await self._ensure_started()
        return True

    def record_dev_extension(self, extension_id: str, path: str) -> None:
        self._extension_registry.record(extension_id, path)

    def forget_dev_extension(self, extension_id: str) -> None:
        self._extension_registry.remove(extension_id)

    def dev_extensions(self) -> list[JsonValue]:
        return [{"id": item.id, "path": item.path} for item in self._extension_registry.items()]

    async def _set_chromium_developer_state(
        self,
        enabled: bool,
        *,
        extension_ids: list[str] | None = None,
        update_profile_mode: bool = True,
        context: BrowserContext | None = None,
    ) -> JsonObject:
        context = context or await self._ensure_started()
        existing = set(context.pages)
        page = await self._new_page(context, "chrome://extensions/")
        created = page not in existing
        page_id = await self._register_page(page)
        try:
            await page.goto("chrome://extensions/", wait_until="domcontentloaded")
            requested_ids = (
                None if extension_ids is None else [value for value in extension_ids if value]
            )
            result = await page.evaluate(
                DEVELOPER_SYNC_SCRIPT,
                {
                    "enabled": enabled,
                    "extensionIds": requested_ids,
                    "updateProfileMode": update_profile_mode,
                },
            )
            payload = DeveloperSyncResult.model_validate(result)
        except Exception as exc:
            raise BrowserError(f"Chromium developer-mode synchronization failed: {exc}") from exc
        finally:
            if created:
                with contextlib.suppress(Exception):
                    await asyncio.wait_for(
                        page.close(), timeout=self.developer_sync_timeout_ms / 1000
                    )
                self._forget_page(page_id)

        self._update_managed_user_scripts(set(payload.eligibleExtensionIds), extension_ids)
        details = payload.failure_details()
        if details:
            raise BrowserError(f"Chromium userScripts access synchronization failed: {details}")
        return payload.response(enabled)

    def _update_managed_user_scripts(
        self, eligible_ids: set[str], requested_ids: list[str] | None
    ) -> None:
        if requested_ids is None:
            self._managed_user_scripts_extension_ids = eligible_ids
            return
        for extension_id in requested_ids:
            if extension_id in eligible_ids:
                self._managed_user_scripts_extension_ids.add(extension_id)
            else:
                self._managed_user_scripts_extension_ids.discard(extension_id)

    async def sync_dev_extension_user_scripts(self, extension_id: str) -> JsonObject:
        result = await self._set_chromium_developer_state(
            self._developer_access_enabled,
            extension_ids=[extension_id],
            update_profile_mode=False,
        )
        return {
            "extension_id": extension_id,
            "user_scripts_managed": extension_id in self._managed_user_scripts_extension_ids,
            "user_scripts_enabled": (
                self._developer_access_enabled
                if extension_id in self._managed_user_scripts_extension_ids
                else False
            ),
            **result,
        }

    async def _apply_color_scheme(self, page: Page) -> None:
        scheme = None if self._color_scheme == "system" else self._color_scheme
        try:
            await page.emulate_media(color_scheme=scheme)
        except Exception as exc:
            raise BrowserError(f"browser color scheme update failed: {exc}") from exc

    def _on_context_page(self, page: Page) -> None:
        self._schedule_page_task(self._register_new_context_page(page))

    async def _register_new_context_page(self, page: Page) -> None:
        page_id = await self._register_page(page)
        await self._configure_new_page(page_id, page)

    def mark_page_activity(self, page_id: str) -> None:
        self._tab_activity.touch(page_id)

    @asynccontextmanager
    async def page_operation(self, page_id: str) -> AsyncIterator[None]:
        async with self._tab_activity.operation(page_id):
            yield

    @asynccontextmanager
    async def target_operation(self, target_id: str) -> AsyncIterator[None]:
        await self._ensure_started()
        for page_id, page in list(self._pages.items()):
            if not page.is_closed() and page_id == target_id:
                async with self.page_operation(page_id):
                    yield
                return
        raise BrowserError("browser debugging target not found")

    def _schedule_page_task(self, operation: Coroutine[object, object, None]) -> None:
        task = asyncio.create_task(operation, name="browser-page-maintenance")
        self._page_tasks.add(task)

        def finished(item: asyncio.Task[None]) -> None:
            self._page_tasks.discard(item)
            if not item.cancelled():
                item.exception()

        task.add_done_callback(finished)

    async def stop_background_tasks(self) -> None:
        tasks = tuple(self._page_tasks)
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)

    async def _install_activity_events(self, page_id: str, page: Page) -> None:
        binding = "__briareusActivity_" + uuid.uuid4().hex
        script = """(() => {
          const binding = '__BINDING__';
          window.__briareusActivityController?.abort();
          const controller = new AbortController();
          window.__briareusActivityController = controller;
          let last = -1000;
          for (const name of ['pointerdown','keydown','input','wheel'])
            addEventListener(name, event => {
              if (!event.isTrusted || performance.now() - last < 250) return;
              last = performance.now();
              window[binding]().catch(() => {});
            }, {capture:true, passive:true, signal:controller.signal});
        })()""".replace("__BINDING__", binding)
        with contextlib.suppress(Exception):
            await page.expose_binding(binding, lambda _source: self.mark_page_activity(page_id))
            await page.add_init_script(script)
            await page.evaluate(script)

    async def _configure_new_page(self, page_id: str, page: Page) -> None:
        if sum(not item.is_closed() for item in self._pages.values()) > self._tab_policy.max_tabs:
            await page.close()
            self._forget_page(page_id)
            return
        await self._apply_color_scheme(page)

    def _queue_title_refresh(self, page_id: str, page: Page) -> None:
        if page_id in self._title_refreshing:
            return
        now = self._tab_activity.clock()
        if now - self._title_refreshed_at.get(page_id, -100) < 10:
            return
        self._title_refreshing.add(page_id)
        self._schedule_page_task(self._refresh_title(page_id, page))

    async def _refresh_title(self, page_id: str, page: Page) -> None:
        try:
            async with self._title_semaphore:
                title = await self._page_title(page)
                if page_id in self._pages and title:
                    self._page_titles[page_id] = title
                self._title_refreshed_at[page_id] = self._tab_activity.clock()
        finally:
            self._title_refreshing.discard(page_id)

    @staticmethod
    def _reusable_page_group(url: str) -> str:
        parsed = urlsplit(url)
        return (
            parsed.netloc
            if parsed.scheme == "chrome" and parsed.netloc in {"settings", "extensions"}
            else ""
        )

    def _cached_summary(self, page_id: str, page: Page) -> JsonObject:
        self._queue_title_refresh(page_id, page)
        return {
            "page_id": page_id,
            "label": self._page_labels.get(page_id, ""),
            "page_agent_access": self._page_agent_access.get(page_id, True),
            "agent_access": self._agent_access_allowed(page_id),
            "url": page.url,
            "title": self._page_titles.get(page_id, ""),
        }

    async def _new_page(self, context: BrowserContext, url: str = "") -> Page:
        async with self._tab_lock:
            group = self._reusable_page_group(url)
            if group:
                for page in context.pages:
                    if not page.is_closed() and self._reusable_page_group(page.url) == group:
                        return page
            if sum(not page.is_closed() for page in context.pages) >= self._tab_policy.max_tabs:
                raise BrowserTabLimitError(self._tab_policy.max_tabs)
            page = await context.new_page()
            try:
                await self._register_page(page)
            except BaseException:
                with contextlib.suppress(Exception):
                    await page.close()
                raise
            return page

    async def set_tab_policy(
        self, max_tabs: int, idle_close_enabled: bool, idle_timeout_seconds: int
    ) -> JsonObject:
        policy = TabPolicy(
            max_tabs=max_tabs,
            idle_close_enabled=idle_close_enabled,
            idle_timeout_seconds=idle_timeout_seconds,
        )
        async with self._policy_lock:
            self._tab_policy = policy
            await asyncio.to_thread(self._persist_policy)
        return await self.status()

    async def cleanup_idle_tabs(self) -> int:
        if not self._tab_policy.idle_close_enabled or self._manually_stopped:
            return 0
        # Discover tabs after restart, but avoid repeated CDP attach attempts when
        # Chromium is unavailable. Agent-triggered requests are not rate-limited.
        if self._tab_activity.clock() < self._next_idle_reconnect_at:
            return 0
        try:
            await self._ensure_started()
        except Exception:
            self._next_idle_reconnect_at = (
                self._tab_activity.clock() + self.idle_reconnect_backoff_seconds
            )
            raise
        self._next_idle_reconnect_at = 0.0
        removed = 0
        async with self._tab_lock:
            protected = set(self._operator_pages.values())
            for page_id, page in list(self._pages.items()):
                if page.is_closed():
                    self._forget_page(page_id)
                elif page_id not in protected and self._tab_activity.idle(
                    page_id, self._tab_policy.idle_timeout_seconds
                ):
                    with contextlib.suppress(Exception):
                        await page.close()
                        self._forget_page(page_id)
                        removed += 1
        return removed

    async def _close_all_pages(self) -> int:
        context = await self._ensure_started()
        removed = 0
        async with self._tab_lock:
            for page in list(context.pages):
                if not page.is_closed():
                    page_id = await self._register_page(page)
                    await page.close()
                    self._forget_page(page_id)
                    removed += 1
        return removed

    async def close_all(self) -> JsonObject:
        self._require_agent_access()
        removed = await self._close_all_pages()
        return {"closed_count": removed, "selected_page_id": ""}

    async def operator_close_all_pages(self, owner_token: str) -> JsonObject:
        self._require_operator(owner_token)
        removed = await self._close_all_pages()
        result = await self.operator_state(owner_token)
        result["closed_count"] = removed
        return result

    async def set_color_scheme(self, color_scheme: str) -> JsonObject:
        normalized = color_scheme.strip().casefold()
        if normalized not in {"system", "light", "dark"}:
            raise BrowserError("browser color scheme must be system, light, or dark")
        self._color_scheme = cast(Literal["system", "light", "dark"], normalized)
        await asyncio.to_thread(self._persist_policy)
        context = await self._ensure_started()
        updated = 0
        for page in list(context.pages):
            if page.is_closed():
                continue
            await self._apply_color_scheme(page)
            updated += 1
        result = await self.status()
        result["updated_pages"] = updated
        result["native_ui_restart_required"] = True
        return result

    @page_interaction
    async def debug_target(self, page_id: str) -> JsonObject:
        self._require_agent_access(page_id)
        context = await self._ensure_started()
        page = await self._page(page_id)
        if page.url.startswith("devtools://"):
            raise BrowserError("select an application tab for remote debugging")
        session = await context.new_cdp_session(page)
        try:
            info = await session.send("Target.getTargetInfo")
        finally:
            await session.detach()
        target_info = info.get("targetInfo")
        target_id = str(target_info.get("targetId") or "") if isinstance(target_info, dict) else ""
        if not target_id:
            raise BrowserError("selected browser tab has no remote debugging target")
        return {
            "page_id": page_id,
            "target_id": target_id,
            "title": await page.title(),
            "url": page.url,
        }

    async def _target_id(self, page: Page) -> str:
        context = self._context
        if context is None:
            raise BrowserError("browser context is unavailable")
        session = await context.new_cdp_session(page)
        try:
            result = await session.send("Target.getTargetInfo")
            return str(result["targetInfo"]["targetId"])
        finally:
            await session.detach()

    async def _register_page(self, page: Page) -> str:
        key = id(page)
        existing = self._page_ids.get(key)
        if existing:
            return existing
        page_id = await self._target_id(page)
        if not page_id or page.is_closed():
            raise BrowserError("browser tab disappeared during CDP registration")
        # A context event and page listing may register the same target concurrently.
        existing = self._page_ids.get(key)
        if existing:
            return existing
        previous = self._pages.get(page_id)
        if previous is not None and previous is not page:
            self._forget_page(page_id)
        self._pages[page_id] = page
        self._page_ids[key] = page_id
        self._tab_activity.register(page_id)
        if page_id in self._blocked_target_ids:
            self._page_agent_access[page_id] = False
        page.on("download", self._downloads.schedule)
        page.on("close", lambda _page: self._forget_page(page_id, page))
        page.on(
            "framenavigated",
            lambda frame: self.mark_page_activity(page_id) if frame is page.main_frame else None,
        )
        self._schedule_page_task(self._install_activity_events(page_id, page))
        return page_id

    def _forget_page(self, page_id: str, page: Page | None = None) -> None:
        if page is not None and self._pages.get(page_id) is not page:
            return
        self._tab_activity.forget(page_id)
        self._page_titles.pop(page_id, None)
        self._title_refreshed_at.pop(page_id, None)
        page = self._pages.pop(page_id, None)
        if page is not None:
            self._page_ids.pop(id(page), None)
        self._page_labels.pop(page_id, None)
        self._page_agent_access.pop(page_id, None)
        for owner_token, selected_page_id in list(self._operator_pages.items()):
            if selected_page_id == page_id:
                self._operator_pages[owner_token] = ""

    async def _page(self, page_id: str) -> Page:
        await self._ensure_started()
        page = self._pages.get(page_id)
        if page is None or page.is_closed():
            self._forget_page(page_id)
            message = (
                f"browser page not found: {page_id}. The tab may have been closed "
                "by another agent or user, or Chromium, Playwright, or the server "
                "may have restarted."
            )
            if self._tab_policy.idle_close_enabled:
                message += (
                    " Automatic idle-tab cleanup is enabled: an unused tab may be "
                    f"closed after {self._tab_policy.idle_timeout_seconds} seconds."
                )
            raise BrowserStaleStateError(
                message + " Call browser_pages to check the current tabs, or "
                "browser_open with the URL to reopen it and use the new page_id."
            )
        return page

    @staticmethod
    def _url(value: str) -> str:
        value = value.strip()
        try:
            parsed = urlsplit(value)
        except ValueError as exc:
            raise BrowserRequestError("browser URL must be absolute http(s)") from exc
        if parsed.scheme not in {"http", "https"} or not parsed.netloc:
            raise BrowserRequestError("browser URL must be absolute http(s)")
        return value

    @classmethod
    def _operator_url(cls, value: str) -> str:
        value = value.strip()
        if value in {
            "chrome://extensions",
            "chrome://extensions/",
            "chrome://settings",
            "chrome://settings/",
            "chrome://newtab",
            "chrome://newtab/",
            "chrome://version",
            "chrome://version/",
        }:
            return value
        return cls._url(value)

    @staticmethod
    async def _page_title(page: Page) -> str:
        try:
            return await asyncio.wait_for(page.title(), timeout=_PAGE_TITLE_TIMEOUT_SECONDS)
        except Exception:
            # One blocked renderer or navigation race must not hide every other tab.
            return ""

    async def _summary(self, page_id: str, page: Page) -> JsonObject:
        title = await self._page_title(page)
        if title:
            self._page_titles[page_id] = title
        return {
            "page_id": page_id,
            "label": self._page_labels.get(page_id, ""),
            "page_agent_access": self._page_agent_access.get(page_id, True),
            "agent_access": self._agent_access_allowed(page_id),
            "url": page.url,
            "title": title,
        }

    async def _agent_summary(self, page_id: str, page: Page) -> JsonObject:
        if self._agent_access_allowed(page_id):
            return await self._summary(page_id, page)
        return {
            "page_id": page_id,
            "label": self._page_labels.get(page_id, ""),
            "page_agent_access": self._page_agent_access.get(page_id, True),
            "agent_access": False,
            "locked": True,
            "url": "",
            "title": "",
        }

    async def diagnostics(self) -> JsonObject:
        state = await self._control.command("state")
        return {
            "cdp_url": self.cdp_url,
            "process_running": state.running,
            "manually_stopped": state.manually_stopped,
            "profile_dir": str(self.profile_dir),
        }

    async def _observed_runtime(self) -> JsonObject:
        context = self._context
        if context is None or not await self._context_usable():
            return {}
        pages = [page for page in context.pages if not page.is_closed()]
        if not pages:
            return {}
        page = pages[0]
        try:
            observed = await asyncio.wait_for(
                page.evaluate(
                    """() => {
                      const glInfo = (kind) => {
                        const canvas = document.createElement('canvas');
                        const gl = canvas.getContext(kind);
                        if (!gl) return null;
                        const ext = gl.getExtension('WEBGL_debug_renderer_info');
                        return {
                          vendor: ext ? gl.getParameter(ext.UNMASKED_VENDOR_WEBGL) : '',
                          renderer: ext ? gl.getParameter(ext.UNMASKED_RENDERER_WEBGL) : ''
                        };
                      };
                      return {
                        user_agent: navigator.userAgent,
                        user_agent_brands: navigator.userAgentData?.brands ?? [],
                        language: navigator.language,
                        languages: navigator.languages,
                        intl_locale: Intl.DateTimeFormat().resolvedOptions().locale,
                        timezone: Intl.DateTimeFormat().resolvedOptions().timeZone,
                        webdriver: navigator.webdriver,
                        webgl: glInfo('webgl'),
                        webgl2: glInfo('webgl2'),
                        screen: {width: screen.width, height: screen.height}
                      };
                    }"""
                ),
                timeout=3.0,
            )
        except Exception:
            return {}
        return cast(JsonObject, observed) if isinstance(observed, dict) else {}

    async def status(self) -> JsonObject:
        # Health/status polling must never initiate expensive CDP recovery.
        remote_state = await self._control.command("state")
        process_running = remote_state.running
        if not self._start_lock.locked():
            self._manually_stopped = remote_state.manually_stopped
        cdp_reachable = process_running and await self._cdp_reachable()
        context_usable = (
            cdp_reachable and not self._start_lock.locked() and await self._context_usable()
        )
        pages: list[JsonValue] = []
        if context_usable and self._context is not None:
            active_pages = [page for page in list(self._context.pages) if not page.is_closed()]
            page_ids = await asyncio.gather(*(self._register_page(page) for page in active_pages))
            pages.extend(
                await asyncio.gather(
                    *(
                        self._agent_summary(page_id, page)
                        for page_id, page in zip(page_ids, active_pages, strict=True)
                    )
                )
            )
        observed = await self._observed_runtime() if context_usable else {}
        running = bool(process_running and cdp_reachable and context_usable)
        return {
            "running": running,
            "process_running": process_running,
            "manually_stopped": self._manually_stopped,
            "cdp_reachable": cdp_reachable,
            "context_usable": context_usable,
            "agent_access_enabled": self._agent_access_enabled,
            "developer_access_enabled": self._developer_access_enabled,
            "developer_access_effective": self.developer_access_effective,
            "developer_backend": "cdp",
            "developer_backend_connected": cdp_reachable,
            "headless": self.headless,
            "browser": "chromium",
            "capabilities": {
                "set_viewport": True,
                "set_theme": True,
                "remote_devtools": True,
                "correlated_restore": True,
            },
            "color_scheme": self._color_scheme,
            "locale": self.locale,
            "accept_language": self.accept_language,
            "display": "" if self.headless else self.display,
            "xvfb_enabled": self.xvfb_enabled,
            "timezone": self.timezone,
            "posix_locale": self.posix_locale,
            "chromium_args": list(self.chromium_args),
            "executable_path": self.executable_path,
            "profile_dir": str(self.profile_dir),
            "dev_extensions": self.dev_extensions(),
            "managed_user_scripts_extension_count": len(self._managed_user_scripts_extension_ids),
            "user_scripts_follow_developer_access": True,
            "user_scripts_sync_error": self._user_scripts_sync_error,
            "observed": observed,
            "tab_policy": self._tab_policy.to_json(),
            "page_count": len(pages),
            "pages": pages,
        }

    async def pages(self) -> JsonObject:
        if not self._manually_stopped:
            await self._ensure_started()
        status = await self.status()
        raw_pages = status.get("pages")
        pages = raw_pages if isinstance(raw_pages, list) else []
        return {"count": len(pages), "pages": pages}

    @page_interaction
    async def open(self, url: str, page_id: str = "") -> JsonObject:
        target_url = self._operator_url(url)
        context = await self._ensure_started()
        self._require_agent_access(page_id)
        reuse_allowed = not page_id
        if page_id:
            page = await self._page(page_id)
        else:
            page = await self._new_page(context, target_url)
            page_id = await self._register_page(page)
        self._require_agent_access(page_id)
        group = self._reusable_page_group(target_url)
        if reuse_allowed and group and self._reusable_page_group(page.url) == group:
            await page.bring_to_front()
            return self._cached_summary(page_id, page)
        response = await page.goto(target_url, wait_until="domcontentloaded")
        result = await self._summary(page_id, page)
        result["http_status"] = response.status if response is not None else None
        return result

    @page_interaction
    async def snapshot(
        self,
        page_id: str,
        *,
        max_text_chars: int | None = None,
        max_elements: int | None = None,
    ) -> JsonObject:
        self._require_agent_access(page_id)
        page = await self._page(page_id)
        text_limit = min(
            max_text_chars or self.max_snapshot_text_chars,
            self.max_snapshot_text_chars,
        )
        element_limit = min(
            max_elements or self.max_snapshot_elements,
            self.max_snapshot_elements,
        )
        if text_limit <= 0 or element_limit <= 0:
            raise BrowserError("snapshot limits must be positive")
        text = await page.locator("body").inner_text(timeout=self.timeout_ms)
        text_truncated = len(text) > text_limit
        if text_truncated:
            text = text[:text_limit]
        raw_elements: object = await page.evaluate(
            """
            (limit) => {
              document.querySelectorAll('[data-koba-ref]').forEach(
                (el) => el.removeAttribute('data-koba-ref')
              );
              const selector = [
                'a[href]', 'button', 'input', 'textarea', 'select', 'summary',
                '[role="button"]', '[role="link"]', '[role="checkbox"]',
                '[role="radio"]', '[role="tab"]', '[contenteditable="true"]'
              ].join(',');
              const nodes = Array.from(document.querySelectorAll(selector))
                .filter((el) => {
                  if (el.matches('input[type="file"]')) return true;
                  const style = window.getComputedStyle(el);
                  return style.visibility !== 'hidden' && style.display !== 'none' &&
                    el.getClientRects().length > 0;
                })
                .slice(0, limit);
              return nodes.map((el, index) => {
                const ref = `e${index + 1}`;
                el.setAttribute('data-koba-ref', ref);
                const text = (el.innerText || el.textContent || '').trim();
                const inputType = (el.getAttribute('type') || '').toLowerCase();
                const value = inputType === 'password'
                  ? '<redacted>'
                  : ('value' in el ? String(el.value || '') : '');
                return {
                  ref,
                  tag: el.tagName.toLowerCase(),
                  role: el.getAttribute('role') || '',
                  type: el.getAttribute('type') || '',
                  name: el.getAttribute('aria-label') || el.getAttribute('title') ||
                    el.getAttribute('placeholder') || text.slice(0, 240),
                  href: el.getAttribute('href') || '',
                  value: value.slice(0, 240),
                  disabled: Boolean(el.disabled),
                };
              });
            }
            """,
            element_limit,
        )
        if not isinstance(raw_elements, list):
            raise BrowserError("browser snapshot returned invalid element data")
        elements = cast(list[JsonValue], raw_elements)
        summary = await self._summary(page_id, page)
        summary.update(
            {
                "text": text,
                "text_truncated": text_truncated,
                "elements": elements,
                "element_count": len(elements),
            }
        )
        return summary

    async def _locator(self, page_id: str, ref: str) -> tuple[Page, Locator]:
        self._require_agent_access(page_id)
        page = await self._page(page_id)
        ref = ref.strip()
        if not ref:
            raise BrowserError("element ref is required")
        locator = page.locator(f'[data-koba-ref="{ref}"]')
        if await locator.count() != 1:
            raise BrowserStaleStateError(
                f"element ref {ref!r} is stale or ambiguous; take a new browser_snapshot"
            )
        return page, locator

    @page_interaction
    async def click(self, page_id: str, ref: str) -> JsonObject:
        page, locator = await self._locator(page_id, ref)
        try:
            await locator.click(timeout=self.click_timeout_ms)
        except PlaywrightTimeoutError as exc:
            message = str(exc)
            if (
                "intercepts pointer events" in message
                or "another element would receive the click" in message
            ):
                raise BrowserRequestError(
                    "browser click blocked by another element; close the overlay "
                    "or take a new browser_snapshot"
                ) from exc
            raise
        await page.wait_for_timeout(150)
        return await self._summary(page_id, page)

    @page_interaction
    async def fill(self, page_id: str, ref: str, value: str, *, press_enter: bool) -> JsonObject:
        page, locator = await self._locator(page_id, ref)
        await locator.fill(value)
        if press_enter:
            await locator.press("Enter")
            await page.wait_for_timeout(150)
        return await self._summary(page_id, page)

    @page_interaction
    async def press(self, page_id: str, ref: str, key: str) -> JsonObject:
        page, locator = await self._locator(page_id, ref)
        await locator.press(key)
        await page.wait_for_timeout(100)
        return await self._summary(page_id, page)

    @page_interaction
    async def select_option(self, page_id: str, ref: str, value: str) -> JsonObject:
        page, locator = await self._locator(page_id, ref)
        selected = await locator.select_option(value=value)
        result = await self._summary(page_id, page)
        result["selected"] = cast(list[JsonValue], selected)
        return result

    @page_interaction
    async def upload(self, page_id: str, ref: str, workspace_path: str) -> JsonObject:
        page, locator = await self._locator(page_id, ref)
        source = self.workspace.path_for(workspace_path)
        if not source.is_file():
            raise BrowserError(f"upload path is not a file: {workspace_path}")
        await locator.set_input_files(str(source))
        result = await self._summary(page_id, page)
        result["workspace_path"] = self.workspace.relative(source)
        return result

    @page_interaction
    async def download(
        self,
        page_id: str,
        ref: str,
        workspace_path: str = "",
        *,
        overwrite: bool = False,
    ) -> JsonObject:
        page, locator = await self._locator(page_id, ref)
        target = self.workspace.target_path(workspace_path) if workspace_path.strip() else None
        if target is not None and target.is_dir():
            raise BrowserError(f"destination is a directory: {workspace_path}")
        if target is not None and target.exists() and not overwrite:
            raise BrowserError(f"destination already exists: {workspace_path}")
        async with page.expect_download() as download_info:
            await locator.click()
        download = await download_info.value
        try:
            saved = await self._downloads.saved(download)
        except BrowserDownloadError as error:
            raise BrowserError(str(error)) from error
        path = self.workspace.relative(saved)
        if target is not None and target != saved:
            result = self.workspace.move(path, self.workspace.relative(target), overwrite=overwrite)
        else:
            result = self.workspace.info(path)
        result["suggested_filename"] = download.suggested_filename
        return result

    @page_interaction
    async def screenshot(
        self,
        page_id: str,
        workspace_path: str,
        *,
        full_page: bool,
        overwrite: bool,
    ) -> JsonObject:
        self._require_agent_access(page_id)
        page = await self._page(page_id)
        target = self.workspace.target_path(workspace_path)
        if target.exists() and not overwrite:
            raise BrowserError(f"destination already exists: {workspace_path}")
        target.parent.mkdir(parents=True, exist_ok=True)
        await page.screenshot(path=str(target), full_page=full_page)
        return self.workspace.info(self.workspace.relative(target))

    @page_interaction
    async def wait(
        self,
        page_id: str,
        *,
        state: str,
        timeout_seconds: float,
    ) -> JsonObject:
        self._require_agent_access(page_id)
        page = await self._page(page_id)
        normalized = state.strip().casefold()
        if normalized not in {"load", "domcontentloaded", "networkidle"}:
            raise BrowserError("wait state must be load, domcontentloaded, or networkidle")
        if not 0 < timeout_seconds <= 120:
            raise BrowserError("timeout_seconds must be between 0 and 120")
        load_state = cast(
            Literal["load", "domcontentloaded", "networkidle"],
            normalized,
        )
        await page.wait_for_load_state(load_state, timeout=timeout_seconds * 1000)
        return await self._summary(page_id, page)

    @page_interaction
    async def back(self, page_id: str) -> JsonObject:
        self._require_agent_access(page_id)
        page = await self._page(page_id)
        await page.go_back(wait_until="domcontentloaded")
        return await self._summary(page_id, page)

    @page_interaction
    async def reload(self, page_id: str) -> JsonObject:
        self._require_agent_access(page_id)
        page = await self._page(page_id)
        response = await page.reload(wait_until="domcontentloaded")
        result = await self._summary(page_id, page)
        result["http_status"] = response.status if response is not None else None
        return result

    async def close_page(self, page_id: str) -> JsonObject:
        self._require_agent_access(page_id)
        page = await self._page(page_id)
        await page.close()
        self._forget_page(page_id)
        return {"page_id": page_id, "closed": True}

    @page_interaction
    async def set_viewport(self, page_id: str, width: int, height: int) -> JsonObject:
        self._require_agent_access(page_id)
        if not 320 <= width <= 7680 or not 240 <= height <= 4320:
            raise BrowserError("browser viewport must be between 320x240 and 7680x4320")
        page = await self._page(page_id)
        if page.is_closed():
            raise BrowserError(f"browser page is closed: {page_id}")
        try:
            await page.set_viewport_size({"width": width, "height": height})
            measured = await page.evaluate(
                "() => ({width: window.innerWidth, height: window.innerHeight})"
            )
        except Exception as exc:
            raise BrowserError(f"browser viewport update failed: {exc}") from exc
        actual_width = width
        actual_height = height
        if isinstance(measured, dict):
            raw_width = measured.get("width")
            raw_height = measured.get("height")
            if isinstance(raw_width, (int, float)):
                actual_width = int(raw_width)
            if isinstance(raw_height, (int, float)):
                actual_height = int(raw_height)
        result = await self._summary(page_id, page)
        result["viewport"] = {"width": actual_width, "height": actual_height}
        result["requested_viewport"] = {"width": width, "height": height}
        return result

    @page_interaction
    async def set_page_label(self, page_id: str, label: str) -> JsonObject:
        self._require_agent_access(page_id)
        page = await self._page(page_id)
        normalized = label.strip()
        if len(normalized) > 120:
            raise BrowserError("browser page label must be at most 120 characters")
        async with self._policy_lock:
            if normalized:
                self._page_labels[page_id] = normalized
            else:
                self._page_labels.pop(page_id, None)
        return await self._summary(page_id, page)

    async def operator_set_page_label(
        self, owner_token: str, page_id: str, label: str
    ) -> JsonObject:
        self._require_operator(owner_token)
        page = await self._page(page_id)
        normalized = label.strip()
        if len(normalized) > 120:
            raise BrowserError("browser page label must be at most 120 characters")
        async with self._policy_lock:
            if normalized:
                self._page_labels[page_id] = normalized
            else:
                self._page_labels.pop(page_id, None)
        return await self._summary(page_id, page)

    async def operator_set_page_agent_access(
        self, owner_token: str, page_id: str, allowed: bool
    ) -> JsonObject:
        self._require_operator(owner_token)
        page = await self._page(page_id)
        target_id = await self._target_id(page)
        async with self._policy_lock:
            if allowed:
                self._page_agent_access.pop(page_id, None)
                self._blocked_target_ids.discard(target_id)
            else:
                self._page_agent_access[page_id] = False
                self._blocked_target_ids.add(target_id)
            await asyncio.to_thread(self._persist_policy)
        return await self._summary(page_id, page)

    async def operator_set_agent_access(self, owner_token: str, allowed: bool) -> JsonObject:
        self._require_operator(owner_token)
        async with self._policy_lock:
            self._agent_access_enabled = allowed
            await asyncio.to_thread(self._persist_policy)
        return {
            "agent_access_enabled": self._agent_access_enabled,
            "developer_access_effective": self.developer_access_effective,
        }

    async def operator_set_developer_access(self, owner_token: str, allowed: bool) -> JsonObject:
        self._require_operator(owner_token)
        previous = self._developer_access_enabled
        sync_result: JsonObject = {
            "in_developer_mode": None,
            "user_scripts_enabled": allowed,
            "user_scripts_extension_count": 0,
            "extensions": [],
        }
        if allowed != previous:
            try:
                sync_result = await self._set_chromium_developer_state(allowed)
            except Exception:
                with contextlib.suppress(Exception):
                    await self._set_chromium_developer_state(previous)
                raise
        self._user_scripts_sync_error = ""
        async with self._policy_lock:
            self._developer_access_enabled = allowed
            await asyncio.to_thread(self._persist_policy)
        return {
            "developer_access_enabled": self._developer_access_enabled,
            "developer_access_effective": self.developer_access_effective,
            **sync_result,
        }

    async def _operator_page_items(self) -> list[JsonValue]:
        if self._manually_stopped:
            return []
        context = await self._ensure_started()
        items: list[JsonValue] = []
        for page in list(context.pages):
            if page.is_closed():
                continue
            page_id = await self._register_page(page)
            self._queue_title_refresh(page_id, page)
            items.append(
                {
                    "page_id": page_id,
                    "label": self._page_labels.get(page_id, ""),
                    "page_agent_access": self._page_agent_access.get(page_id, True),
                    "agent_access": self._agent_access_allowed(page_id),
                    "url": page.url,
                    "title": self._page_titles.get(page_id, ""),
                }
            )
        return items

    async def _prepare_operator_start(self) -> None:
        if self._manually_stopped:
            return
        context = await self._ensure_started()
        pages = [page for page in context.pages if not page.is_closed()]
        if pages and any(page.url != "about:blank" for page in pages):
            return
        page = pages[0] if pages else await self._new_page(context, "chrome://newtab/")
        await page.goto("chrome://newtab/", wait_until="domcontentloaded")

    async def operator_acquire(self) -> JsonObject:
        async with self._reset_lock:
            await self._prepare_operator_start()
            page_items = await self._operator_page_items()
        selected_page_id = (
            str(page_items[0].get("page_id") or "")
            if page_items and isinstance(page_items[0], dict)
            else ""
        )
        owner_token = uuid.uuid4().hex
        async with self._operator_lock:
            self._operator_pages[owner_token] = selected_page_id
        return {
            "owner_token": owner_token,
            "selected_page_id": selected_page_id,
        }

    async def operator_release(self, owner_token: str) -> None:
        pointer = self._operator_pointer_sessions.pop(owner_token, None)
        if pointer is not None:
            with contextlib.suppress(Exception):
                await pointer[1].detach()
        async with self._operator_lock:
            self.mark_page_activity(self._operator_pages.get(owner_token, ""))
            self._operator_pages.pop(owner_token, None)

    async def operator_state(self, owner_token: str) -> JsonObject:
        async with self._reset_lock:
            return await self._operator_state(owner_token)

    async def _operator_state(self, owner_token: str) -> JsonObject:
        self._require_operator(owner_token)
        page_items = await self._operator_page_items()
        valid_ids = [
            str(item.get("page_id"))
            for item in page_items
            if isinstance(item, dict) and item.get("page_id")
        ]
        selected_page_id = self._operator_pages.get(owner_token, "")
        if selected_page_id not in valid_ids:
            selected_page_id = next(iter(valid_ids), "")
            async with self._operator_lock:
                if owner_token in self._operator_pages:
                    self._operator_pages[owner_token] = selected_page_id
        return {
            "control": "shared",
            "running": self._context is not None and not self._manually_stopped,
            "manually_stopped": self._manually_stopped,
            "selected_page_id": selected_page_id,
            "pages": page_items,
            "page_count": len(page_items),
            "operator_count": len(self._operator_pages),
            "agent_access_enabled": self._agent_access_enabled,
            "developer_access_enabled": self._developer_access_enabled,
            "developer_access_effective": self.developer_access_effective,
            "developer_backend": "cdp",
            "can_reopen_closed_tab": bool(self._closed_pages),
            "capabilities": {
                "set_viewport": True,
                "set_theme": True,
                "remote_devtools": True,
            },
            "color_scheme": self._color_scheme,
            "viewport": {"width": self.viewport_width, "height": self.viewport_height},
            "screen": {"width": self.screen_width, "height": self.screen_height},
        }

    async def operator_select_page(self, owner_token: str, page_id: str) -> None:
        self._require_operator(owner_token)
        await self._page(page_id)
        async with self._operator_lock:
            self.mark_page_activity(self._operator_pages.get(owner_token, ""))
            self.mark_page_activity(page_id)
            self._operator_pages[owner_token] = page_id

    async def operator_cdp_session(self, owner_token: str, page_id: str) -> tuple[Page, CDPSession]:
        self._require_operator(owner_token)
        context = await self._ensure_started()
        page = await self._page(page_id)
        return page, await context.new_cdp_session(page)

    @page_interaction
    async def operator_new_page(self, owner_token: str, url: str = "") -> JsonObject:
        self._require_operator(owner_token)
        context = await self._ensure_started()
        target_url = self._operator_url(url) if url.strip() else "chrome://newtab/"
        page = await self._new_page(context, target_url)
        page_id = await self._register_page(page)
        group = self._reusable_page_group(target_url)
        reused = bool(group and self._reusable_page_group(page.url) == group)
        if target_url and not reused:
            await page.goto(target_url, wait_until="domcontentloaded")
        async with self._operator_lock:
            self._operator_pages[owner_token] = page_id
        if reused:
            await page.bring_to_front()
            return self._cached_summary(page_id, page)
        return await self._summary(page_id, page)

    @page_interaction
    async def operator_navigate(self, owner_token: str, page_id: str, url: str) -> JsonObject:
        self._require_operator(owner_token)
        page = await self._page(page_id)
        response = await page.goto(self._operator_url(url), wait_until="domcontentloaded")
        result = await self._summary(page_id, page)
        result["http_status"] = response.status if response is not None else None
        return result

    async def operator_clean_app(
        self,
        owner_token: str,
        page_id: str,
    ) -> JsonObject:
        self._require_operator(owner_token)
        context = await self._ensure_started()
        page = await self._page(page_id)
        parsed = urlsplit(page.url)
        if parsed.scheme not in {"http", "https"} or not parsed.netloc:
            raise BrowserError("Clean App requires an http(s) application tab")
        origin = f"{parsed.scheme}://{parsed.netloc}"
        session = await context.new_cdp_session(page)
        deleted_cookies = 0
        try:
            cookie_payload = await session.send("Network.getCookies", {"urls": [page.url]})
            cookies = cookie_payload.get("cookies", [])
            if isinstance(cookies, list):
                for cookie in cookies:
                    if not isinstance(cookie, dict):
                        continue
                    name = cookie.get("name")
                    domain = cookie.get("domain")
                    path = cookie.get("path")
                    if not all(isinstance(value, str) for value in (name, domain, path)):
                        continue
                    await session.send(
                        "Network.deleteCookies",
                        {"name": name, "domain": domain, "path": path},
                    )
                    deleted_cookies += 1
            await session.send(
                "Storage.clearDataForOrigin",
                {"origin": origin, "storageTypes": "all"},
            )
        finally:
            await session.detach()
        await page.reload(wait_until="domcontentloaded")
        result = await self._summary(page_id, page)
        result["cleaned_app"] = True
        result["cleaned_origin"] = origin
        result["deleted_cookie_count"] = deleted_cookies
        return result

    async def operator_clean_browser(self, owner_token: str) -> JsonObject:
        self._require_operator(owner_token)
        async with self._reset_lock:
            # Block agents before destroying the credential-bearing profile.
            async with self._policy_lock:
                self._agent_access_enabled = False
                self._developer_access_enabled = False

            async with self._start_lock:
                self._manually_stopped = True
                await self._stop_runtime(stop_display=True)
            self._closed_pages.clear()
            self._extension_registry.clear()
            await asyncio.to_thread(shutil.rmtree, self.profile_dir, True)
            state_root = self.profile_dir.parent
            for name in ("cache", "config", "crash"):
                await asyncio.to_thread(shutil.rmtree, state_root / name, True)
            self.profile_dir.mkdir(parents=True, exist_ok=True)
            await asyncio.to_thread(self._persist_policy)

            async with self._start_lock:
                await self._control.command("start")
                self._manually_stopped = False
                self._next_idle_reconnect_at = 0.0
                await self._start_with_timeout()
            context = self._context
            if context is None:
                raise BrowserError("browser failed to restart after clean")
            await self._prepare_operator_start()
            page_items: list[JsonValue] = []
            for page in list(context.pages):
                if page.is_closed():
                    continue
                page_id = await self._register_page(page)
                page_items.append(await self._summary(page_id, page))
            if not page_items:
                page = await context.new_page()
                page_id = await self._register_page(page)
                page_items = [await self._summary(page_id, page)]
            first_page = page_items[0] if page_items else None
            selected_page_id = (
                str(first_page.get("page_id") or "") if isinstance(first_page, dict) else ""
            )
            async with self._operator_lock:
                for token in list(self._operator_pages):
                    self._operator_pages[token] = selected_page_id
            return {
                "cleaned": True,
                "agent_access_enabled": False,
                "developer_access_enabled": False,
                "developer_access_effective": False,
                "selected_page_id": selected_page_id,
                "page_count": len(page_items),
            }

    @page_interaction
    async def operator_back(self, owner_token: str, page_id: str) -> JsonObject:
        self._require_operator(owner_token)
        page = await self._page(page_id)
        await page.go_back(wait_until="domcontentloaded")
        return await self._summary(page_id, page)

    @page_interaction
    async def operator_reload(self, owner_token: str, page_id: str) -> JsonObject:
        self._require_operator(owner_token)
        page = await self._page(page_id)
        await page.reload(wait_until="domcontentloaded")
        return await self._summary(page_id, page)

    @page_interaction
    async def operator_reopen_closed_page(self, owner_token: str) -> JsonObject:
        # Keep close/reopen ordered across all operator connections. Retain the
        # exact record until a replacement is registered and navigated.
        async with self._reset_lock, self._closed_tabs_lock:
            self._require_operator(owner_token)
            if not self._closed_pages:
                raise BrowserRequestError("no recently closed browser tab")
            item = self._closed_pages[-1]
            url = self._operator_url(item.url) if item.url != "about:blank" else item.url
            context = await self._ensure_started()
            page = await self._new_page(context)
            page_id = ""
            try:
                page_id = await self._register_page(page)
                # Restore the original access policy before exposing the page
                # to its target URL, including while navigation is pending.
                if item.label:
                    self._page_labels[page_id] = item.label
                if not item.agent_access:
                    self._page_agent_access[page_id] = False
                if url != "about:blank":
                    await page.goto(url, wait_until="domcontentloaded")
                result = await self._summary(page_id, page)
                if page.is_closed():
                    raise BrowserStaleStateError("restored browser tab disappeared")
                async with self._operator_lock:
                    self._require_operator(owner_token)
                    self._operator_pages[owner_token] = page_id
                self._closed_pages.pop()
            except BaseException:
                # The failed replacement is ours, not a pre-existing tab.
                # Never discard the history entry on failure or cancellation.
                with contextlib.suppress(Exception):
                    await page.close()
                    if page_id:
                        self._forget_page(page_id, page)
                raise
            result["reopened"] = True
            return result

    async def operator_close_page(self, owner_token: str, page_id: str) -> JsonObject:
        async with self._reset_lock, self._closed_tabs_lock:
            self._require_operator(owner_token)
            page = await self._page(page_id)
            url = page.url
            item = ClosedTab(
                url=url or "about:blank",
                label=self._page_labels.get(page_id, ""),
                agent_access=self._page_agent_access.get(page_id, True),
            )
            # Do not publish a restore entry for a failed close.
            await page.close()
            if not url.startswith("devtools://"):
                self._closed_pages.append(item)
                del self._closed_pages[:-20]
            self._forget_page(page_id)
            async with self._operator_lock:
                if self._operator_pages.get(owner_token) == page_id:
                    self._operator_pages[owner_token] = ""
            return {"page_id": page_id, "closed": True}

    async def _operator_pointer_session(
        self, owner_token: str, page_id: str, page: Page
    ) -> CDPSession:
        previous = self._operator_pointer_sessions.get(owner_token)
        if previous is not None:
            if previous[0] == page_id:
                return previous[1]
            self._operator_pointer_sessions.pop(owner_token, None)
            with contextlib.suppress(Exception):
                await previous[1].detach()
        context = await self._ensure_started()
        session = await context.new_cdp_session(page)
        self._operator_pointer_sessions[owner_token] = (page_id, session)
        return session

    @page_interaction
    async def operator_mouse(
        self,
        owner_token: str,
        page_id: str,
        *,
        event_type: str,
        x: float,
        y: float,
        button: str,
        click_count: int,
        delta_x: float,
        delta_y: float,
        buttons: int = 0,
    ) -> None:
        self._require_operator(owner_token)
        if event_type not in {"mouseMoved", "mouseWheel", "mousePressed", "mouseReleased"}:
            raise BrowserError("unsupported mouse event")
        page = await self._page(page_id)
        session = await self._operator_pointer_session(owner_token, page_id, page)
        is_button_event = event_type in {"mousePressed", "mouseReleased"}
        payload: JsonObject = {
            "type": event_type,
            "x": x,
            "y": y,
            "button": (button if button in {"left", "middle", "right"} else "left")
            if is_button_event
            else "none",
            "buttons": buttons,
            "clickCount": max(1, click_count) if is_button_event else 0,
        }
        if event_type == "mousePressed" and not buttons:
            # Older operator clients omit buttons; infer the pressed bit for CDP.
            payload["buttons"] = {"left": 1, "right": 2, "middle": 4}.get(button, 1)
        if event_type == "mouseWheel":
            payload["deltaX"] = delta_x
            payload["deltaY"] = delta_y
        try:
            await session.send("Input.dispatchMouseEvent", payload)
        except Exception:
            # A disconnected CDP session must never poison the next input event.
            if self._operator_pointer_sessions.get(owner_token) == (page_id, session):
                self._operator_pointer_sessions.pop(owner_token, None)
            with contextlib.suppress(Exception):
                await session.detach()
            raise

    @page_interaction
    async def operator_key(self, owner_token: str, page_id: str, key: str) -> None:
        self._require_operator(owner_token)
        if not key.strip():
            raise BrowserError("key is required")
        page = await self._page(page_id)
        await page.keyboard.press(key)

    @page_interaction
    async def operator_text(self, owner_token: str, page_id: str, text: str) -> None:
        self._require_operator(owner_token)
        if len(text) > 100_000:
            raise BrowserError("operator text input is too large")
        page = await self._page(page_id)
        await page.keyboard.insert_text(text)

    @page_interaction
    async def operator_read_selection(self, owner_token: str, page_id: str) -> str:
        self._require_operator(owner_token)
        try:
            async with asyncio.timeout(5):
                page = await self._page(page_id)
                await page.bring_to_front()
                return await read_selection(page)
        except TimeoutError as exc:
            raise BrowserError("clipboard selection timed out") from exc
