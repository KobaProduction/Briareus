"""Server composition root: one filesystem mount, files and terminal capabilities."""

import asyncio
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager, suppress
from pathlib import Path

from briareus_control_panel_client.settings import ControlPanelClientSettings
from briareus_hand_runtime.hand_workflows import hand_version, register_hand_workflow
from briareus_hand_runtime.runtime_common import (
    build_private_mcp,
    management_client,
    private_http_app,
)
from briareus_hand_runtime.settings import PrivateRuntimeSettings
from briareus_service_discovery import ServiceDiscovery, ServiceRegistry
from briareus_tool_annotations import DESTRUCTIVE_LOCAL, READ_ONLY_LOCAL, WRITE_LOCAL
from briareus_workspace.settings import FileSettings
from briareus_workspace.workspace_store import WorkspaceFileStore
from starlette.applications import Starlette
from starlette.routing import Route

from briareus_server.files.file_tools import register_file_tools
from briareus_server.terminal.git_push import git_push_endpoint
from briareus_server.terminal.manager import TerminalManager
from briareus_server.terminal.settings import TerminalSettings
from briareus_server.terminal.tools import register_terminal_tools

_private_settings = PrivateRuntimeSettings()
_panel_settings = ControlPanelClientSettings()
_management = management_client(_panel_settings)
_file_settings = FileSettings()
_terminal_settings = TerminalSettings()
_source_root = Path(__file__).resolve().parent
mcp = build_private_mcp(
    "server",
    _management,
    instructions=(
        "Use skill://server-project-workflow/SKILL.md before opening or creating a Server project. "
        "Inspect existing workspaces, remotes, Git state, branches and worktrees first. "
        "Reuse /workspace/projects/<repo>; never create dated/task-suffixed clones."
    ),
    version=hand_version(_source_root),
)
register_hand_workflow(mcp, _source_root, "server-project-workflow")
_workspace = WorkspaceFileStore(_file_settings.workspace_root)
_git_discovery = ServiceDiscovery(ServiceRegistry())
_manager = TerminalManager(_terminal_settings, _management, git_discovery=_git_discovery)
register_file_tools(
    mcp,
    READ_ONLY_LOCAL,
    WRITE_LOCAL,
    DESTRUCTIVE_LOCAL,
    workspace=_workspace,
    max_file_bytes=_file_settings.upload_max_bytes,
)
register_terminal_tools(mcp, _manager)
app = private_http_app(mcp, _private_settings)
app.router.routes.append(
    Route(
        "/internal/git/push",
        git_push_endpoint(_manager, _panel_settings.service_token),
        methods=["POST"],
    )
)
_previous_lifespan = app.router.lifespan_context


@asynccontextmanager
async def _server_lifespan(application: Starlette) -> AsyncIterator[None]:
    try:
        async with _previous_lifespan(application):
            cleaner = asyncio.create_task(_manager.auto_cleanup(), name="terminal-job-retention")
            try:
                yield
            finally:
                cleaner.cancel()
                with suppress(asyncio.CancelledError):
                    await cleaner
    finally:
        await _git_discovery.close()


app.router.lifespan_context = _server_lifespan
