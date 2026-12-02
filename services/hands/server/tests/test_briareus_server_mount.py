from __future__ import annotations

import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from briareus_server.terminal.manager import TerminalError, TerminalManager
from briareus_server.terminal.settings import TerminalSettings
from briareus_server_mount import ServerMountError, project_path, resolve_mount_path
from briareus_workspace.settings import FileSettings
from briareus_workspace.workspace_store import WorkspaceFileError, WorkspaceFileStore


class ServerMountContracts(unittest.IsolatedAsyncioTestCase):
    def test_one_environment_mount_configures_files_and_terminal(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            environment = {
                "SERVER_MOUNT_PATH": str(root),
                "FILE_WORKSPACE_ROOT": str(root / "obsolete-files"),
                "TERMINAL_WORKSPACE_ROOT": str(root / "obsolete-terminal"),
            }
            with patch.dict("os.environ", environment, clear=True):
                self.assertEqual(FileSettings().workspace_root, root)
                self.assertEqual(TerminalSettings().workspace_root, root)

    async def test_terminal_cache_and_platformio_paths_do_not_replace_home(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            root = base / "workspace"
            home = base / "private-home"
            cache = base / "private-cache"
            platformio = root / "toolchains" / "platformio"
            for name in ("packages", "platforms"):
                (platformio / name).mkdir(parents=True)
            manager = TerminalManager(
                TerminalSettings(workspace_root=root, home=home, cache_root=cache)
            )
            manager.workspace_create("example")
            result = await manager.terminal_exec(
                "example",
                'printf "%s\\n" "$HOME" "$UV_CACHE_DIR" "$GOMODCACHE" '
                '"$PLATFORMIO_PACKAGES_DIR" "$PLATFORMIO_PLATFORMS_DIR"',
                env={"UV_CACHE_DIR": str(base / "override")},
            )
            self.assertEqual(result["exit_code"], 0)
            self.assertEqual(
                str(result["stdout"]).splitlines(),
                [
                    str(home),
                    str(base / "override"),
                    str(cache / "go-mod"),
                    str(platformio / "packages"),
                    str(platformio / "platforms"),
                ],
            )
            self.assertTrue((home / ".terminal" / "jobs").is_dir())
            self.assertTrue(cache.is_dir())

    async def test_terminal_files_browser_download_and_git_destination_share_one_tree(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            root = base / "mount"
            terminal = TerminalManager(TerminalSettings(workspace_root=root, home=base / "home"))
            files = WorkspaceFileStore(FileSettings(workspace_root=root).workspace_root)
            terminal.workspace_create("example")
            result = await terminal.terminal_exec(
                "example", "printf 'created-by-terminal' > original.txt"
            )
            self.assertEqual(result["exit_code"], 0)
            self.assertEqual(
                files.path_for("projects/example/original.txt").read_text(), "created-by-terminal"
            )
            browser_mount = WorkspaceFileStore(root)
            browser_mount.write_text("downloads/browser.txt", "browser-download")
            files.move("downloads/browser.txt", "projects/example/download.txt", overwrite=False)
            checkout = resolve_mount_path(root, "projects/example/repository")
            checkout.mkdir()
            (checkout / "source.txt").write_text("checkout-source")
            result = await terminal.terminal_exec(
                "example", "cat download.txt repository/source.txt > combined.txt"
            )
            self.assertEqual(result["exit_code"], 0)
            self.assertEqual(
                files.path_for("projects/example/combined.txt").read_text(),
                "browser-downloadcheckout-source",
            )
            self.assertFalse((root / "downloads/browser.txt").exists())
            self.assertEqual(project_path(root, "example"), terminal.workspace_path("example"))

    def test_shared_paths_reject_traversal_and_symlink_escape(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            root = base / "mount"
            outside = base / "outside"
            root.mkdir()
            outside.mkdir()
            (root / "escape").symlink_to(outside, target_is_directory=True)
            for value in ("../outside/file", "escape/file"):
                with self.assertRaises(ServerMountError):
                    resolve_mount_path(root, value)
            (root / "projects").symlink_to(outside, target_is_directory=True)
            with self.assertRaises(ServerMountError):
                project_path(root, "example")

    def test_workspace_path_forms_share_the_same_file(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve() / "mount"
            files = WorkspaceFileStore(root)
            relative = "projects/example/file.txt"
            absolute = str(root / relative)
            files.write_text(absolute, "same file", overwrite=False)
            for path in (relative, "/" + relative, absolute, "./" + relative):
                with self.subTest(path=path):
                    self.assertEqual(resolve_mount_path(root, path), root / relative)
                    self.assertEqual(files.info(path)["path"], relative)
                    self.assertEqual(files.sha256(path), files.sha256(relative))
            self.assertEqual(files.list(str(root))["path"], ".")
            self.assertEqual(files.delete(absolute)["path"], relative)
            self.assertFalse((root / relative).exists())

    def test_mount_prefix_cannot_create_a_second_workspace(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve() / "workspace"
            files = WorkspaceFileStore(root)
            prefix = root.relative_to(root.anchor).as_posix()
            for path in (prefix + "/projects/example", str(root / prefix / "projects/example")):
                with self.subTest(path=path):
                    with self.assertRaisesRegex(ServerMountError, "repeated server mount prefix"):
                        resolve_mount_path(root, path)
                    with self.assertRaisesRegex(WorkspaceFileError, "repeated server mount prefix"):
                        files.mkdir(path)
                    with self.assertRaises(WorkspaceFileError):
                        files.write_text(path + "/file.txt", "unexpected")
            self.assertEqual(list(root.iterdir()), [])

    def test_absolute_mount_paths_cannot_escape_through_symlinks(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory).resolve()
            root = base / "workspace"
            root.mkdir()
            (root / "escape").symlink_to(base, target_is_directory=True)
            files = WorkspaceFileStore(root)
            for path in (str(root / "escape/file"), str(root / "../file")):
                with self.assertRaises(ServerMountError):
                    resolve_mount_path(root, path)
                with self.assertRaises(WorkspaceFileError):
                    files.write_text(path, "unexpected")
            self.assertFalse((base / "file").exists())

    def test_project_ids_do_not_escape_the_project_directory(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            manager = TerminalManager(TerminalSettings(workspace_root=root, home=root / "home"))
            for value in ("../escape", "nested/name", ".", "..", "/absolute"):
                with self.assertRaises(TerminalError):
                    manager.workspace_path(value)
