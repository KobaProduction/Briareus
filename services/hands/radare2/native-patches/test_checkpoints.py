"""Static analysis checkpoint regression using synthetic, non-executed PE files."""

from __future__ import annotations

import hashlib
import json
import os
import select
import subprocess
import tempfile
import unittest
from pathlib import Path
from typing import Self

from test_pe_relocations import ALTERNATE_BASE, HEADER, make_pe


class Worker:
    def __init__(self, root: Path, state: Path) -> None:
        env = dict(os.environ, R2MCP_CHECKPOINT_DIR=str(state), R2_NOPLUGINS="0")
        self.process = subprocess.Popen(
            ["r2mcp", "-s", str(root)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=env,
        )
        self.counter = 0
        self.buffer = b""

    def __enter__(self) -> Self:
        self.request(
            "initialize",
            {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "checkpoint-test", "version": "1"},
            },
        )
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        return self

    def __exit__(self, *_: object) -> None:
        process = self.process
        if process.stdin:
            process.stdin.close()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=10)
        if process.stdout:
            process.stdout.close()

    def send(self, message: dict[str, object]) -> None:
        assert self.process.stdin is not None
        self.process.stdin.write(json.dumps(message).encode() + b"\n")
        self.process.stdin.flush()

    def request(self, method: str, params: dict[str, object]) -> dict[str, object]:
        self.counter += 1
        self.send({"jsonrpc": "2.0", "id": self.counter, "method": method, "params": params})
        assert self.process.stdout is not None
        while True:
            while b"\n" in self.buffer:
                line, self.buffer = self.buffer.split(b"\n", 1)
                response = json.loads(line)
                if response.get("id") == self.counter:
                    return response
            if not select.select([self.process.stdout], [], [], 30)[0]:
                raise TimeoutError("Native checkpoint response timed out")
            data = os.read(self.process.stdout.fileno(), 65536)
            if not data:
                raise RuntimeError("Native worker exited without responding")
            self.buffer += data
            if len(self.buffer) > 16 * 1024 * 1024:
                raise RuntimeError("Native test response exceeded limit")

    def tool(self, tool_name: str, **arguments: object) -> dict[str, object]:
        return self.request("tools/call", {"name": tool_name, "arguments": arguments})

    def text(self, tool_name: str, **arguments: object) -> str:
        response = self.tool(tool_name, **arguments)
        result = response.get("result")
        assert isinstance(result, dict) and not result.get("isError"), response
        return "\n".join(item["text"] for item in result["content"] if item["type"] == "text")


class ManagedCheckpointTests(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory(prefix="briareus-checkpoint-")
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.state = self.root / "private-state"
        self.state.mkdir(mode=0o700)
        self.a = self.root / "a.exe"
        self.b = self.root / "b.exe"
        self.base = 0x400000
        self.entry = hex(self.base + 0x1000)
        data = make_pe(64, self.base)
        self.a.write_bytes(data)
        data[HEADER + 1] = 9
        self.b.write_bytes(data)

    def worker(self) -> Worker:
        return Worker(self.root, self.state)

    def analyze(self, w: Worker, path: Path, name: str, comment: str) -> dict[str, str]:
        self.assertIn("opened successfully", w.text("open_file", file_path=str(path)).lower())
        self.assertIn("Analysis completed", w.text("analyze", level=2))
        self.assertEqual(w.text("rename_function", address=self.entry, name=name), "ok")
        self.assertEqual(
            w.text("set_function_prototype", address=self.entry, prototype=f"int {name}(void)"),
            "ok",
        )
        self.assertEqual(w.text("set_comment", address=self.entry, message=comment), "ok")
        self.assertEqual(w.text("use_decompiler", name="ghidra"), "ok")
        result = self.snapshot(w)
        self.assertIn(name, result["prototype"])
        self.assertIn(comment, result["disassembly"])
        self.assertIn("return", result["decompilation"])
        return result

    def snapshot(self, w: Worker) -> dict[str, str]:
        return {
            "count": w.text("list_functions", count=True),
            "prototype": w.text("get_function_prototype", address=self.entry),
            "disassembly": w.text("disassemble_function", address=self.entry),
            "decompilation": w.text("decompile_function", address=self.entry),
            "bytes": w.text("hexdump", address=self.entry, size="6"),
            "relocation": w.text("hexdump", address=hex(self.base + 0x2020), size="8"),
        }

    def reopen(self, w: Worker, path: Path) -> dict[str, str]:
        self.assertIn("Restored analysis checkpoint", w.text("open_file", file_path=str(path)))
        self.assertEqual(w.text("use_decompiler", name="ghidra"), "ok")
        self.assertIn("Re-analysis skipped", w.text("analyze", level=2))
        return self.snapshot(w)

    def test_unknown_return_is_not_a_void_declaration(self) -> None:
        original = self.a.read_bytes()
        with self.worker() as w:
            self.assertIn("opened successfully", w.text("open_file", file_path=str(self.a)).lower())
            self.assertIn("Analysis completed", w.text("analyze", level=2))
            self.assertEqual(
                w.text("rename_function", address=self.entry, name="return_probe"), "ok"
            )
            before = w.text("get_function_prototype", address=self.entry)
            self.assertTrue(before.strip().startswith("? return_probe ("), before)
            response = w.tool(
                "set_function_prototype", address=self.entry, prototype=before.strip()
            )
            self.assertTrue(response["result"]["isError"], response)
            self.assertEqual(w.text("get_function_prototype", address=self.entry), before)
            self.assertEqual(
                w.text(
                    "set_function_prototype",
                    address=self.entry,
                    prototype="void return_probe(void)",
                ),
                "ok",
            )
            declared = w.text("get_function_prototype", address=self.entry)
            self.assertEqual(declared.strip(), "void return_probe ();")
            self.assertEqual(w.text("close_file"), "File closed successfully.")
        with self.worker() as w:
            self.assertIn(
                "Restored analysis checkpoint", w.text("open_file", file_path=str(self.a))
            )
            self.assertEqual(w.text("get_function_prototype", address=self.entry), declared)
            self.assertEqual(w.text("close_file"), "File closed successfully.")
        self.assertEqual(self.a.read_bytes(), original)

    def test_isolation_handoff_and_restart(self) -> None:
        original = [p.read_bytes() for p in (self.a, self.b)]
        with self.worker() as a:
            before = self.analyze(a, self.a, "managed_a", "alpha; beta @ data")
            self.assertIn("already opened", a.text("open_file", file_path=str(self.a)).lower())
            response = a.tool("open_file", file_path=str(self.b))
            self.assertEqual(response["error"]["code"], -32071)
            self.assertEqual(a.process.wait(timeout=10), 0)
        with self.worker() as b:
            other = self.analyze(b, self.b, "managed_b", "separate binary")
            self.assertNotEqual(before["prototype"], other["prototype"])
            self.assertNotEqual(before["bytes"], other["bytes"])
            response = b.tool("open_file", file_path=str(self.a))
            self.assertEqual(response["error"]["code"], -32071)
            self.assertEqual(b.process.wait(timeout=10), 0)
        with self.worker() as a:
            self.assertEqual(before, self.reopen(a, self.a))
            # The last acknowledged mutation already lives in durable storage.
            self.assertEqual(a.text("set_comment", address=self.entry, message="committed"), "ok")
            a.process.kill()
            a.process.wait(timeout=10)
        with self.worker() as a:
            saved = self.reopen(a, self.a)
            self.assertIn("committed", saved["disassembly"])
            self.assertEqual(a.text("close_file"), "File closed successfully.")
        self.assertEqual(original, [p.read_bytes() for p in (self.a, self.b)])
        self.assertEqual(len(list(self.state.glob("*.r2cp"))), 2)

    def test_failed_open_preserves_context(self) -> None:
        with self.worker() as a:
            before = self.analyze(a, self.a, "managed_a", "original")
            checkpoint = next(self.state.glob("*.r2cp"))
            data = checkpoint.read_bytes()
            self.assertEqual(data[:8], b"BRCP0002")
            self.assertEqual(hashlib.sha256(data[:72] + data[104:]).digest(), data[72:104])
            alias = self.root / "alias"
            alias.symlink_to(checkpoint)
            paths = [
                str(checkpoint),
                str(alias),
                "file://" + str(checkpoint),
                "zip://" + str(checkpoint),
                str(self.root / "missing"),
            ]
            for path in paths:
                response = a.tool("open_file", file_path=path)
                self.assertTrue(response["result"]["isError"], path)
                self.assertEqual(before, self.snapshot(a), path)
            with self.worker() as contender:
                response = contender.tool("open_file", file_path=str(self.b))
                self.assertTrue(response["result"]["isError"])
            self.assertEqual(before, self.snapshot(a))
            self.assertEqual(a.text("close_file"), "File closed successfully.")
        checkpoint.write_bytes(data[:-1] + bytes([data[-1] ^ 1]))
        with self.worker() as a:
            response = a.tool("open_file", file_path=str(self.a))
            self.assertTrue(response["result"]["isError"])
        checkpoint.write_bytes(data)
        with self.worker() as a:
            self.assertEqual(before, self.reopen(a, self.a))

    def test_base_and_content_identity(self) -> None:
        with self.worker() as a:
            self.analyze(a, self.a, "managed_a", "base-specific metadata")
            self.assertEqual(a.text("close_file"), "File closed successfully.")
        with self.worker() as a:
            response = a.text("open_file", file_path=str(self.a), baddr=hex(ALTERNATE_BASE))
            self.assertNotIn("Restored analysis checkpoint", response)
            self.assertIn("Analysis completed", a.text("analyze", level=2))
            proto = a.text("get_function_prototype", address=hex(ALTERNATE_BASE + 0x1000))
            self.assertNotIn("managed_a", proto)
            a.text("close_file")
        data = bytearray(self.a.read_bytes())
        data[HEADER + 1] = 11
        self.a.write_bytes(data)
        with self.worker() as a:
            response = a.text("open_file", file_path=str(self.a))
            self.assertNotIn("Restored analysis checkpoint", response)
            self.assertIn("Analysis completed", a.text("analyze", level=2))
            self.assertNotIn("managed_a", a.text("get_function_prototype", address=self.entry))
            a.text("close_file")
        self.assertEqual(len(list(self.state.glob("*.r2cp"))), 3)


if __name__ == "__main__":
    unittest.main()
