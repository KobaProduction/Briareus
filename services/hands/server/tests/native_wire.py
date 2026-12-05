"""Isolated native Server MCP wire acceptance; never uses deployed services."""

import asyncio
import base64
import fnmatch
import hashlib
import json
import os
import socket
import socketserver
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, ClassVar

import httpx
from fastmcp import Client
from fastmcp.skills.client import SkillsClientExtension
from opentelemetry.proto.collector.logs.v1.logs_service_pb2 import ExportLogsServiceRequest
from opentelemetry.proto.collector.metrics.v1.metrics_service_pb2 import ExportMetricsServiceRequest
from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import ExportTraceServiceRequest

ROOT = Path(__file__).resolve().parents[1]
TOKEN = "fixture-token"
OTEL_TOKEN = "fixture-otel-token"
CACHE_KEY = "briareus:v1:system:runtime:terminal"
POLICY = {
    "max_concurrent_processes": 1,
    "max_exec_timeout_seconds": 10,
    "max_job_runtime_seconds": 30,
}


class Valkey(socketserver.StreamRequestHandler):
    """Bounded synthetic RESP endpoint for the exact native private contracts."""

    values: ClassVar[dict[str, str]] = {}
    reads: ClassVar[list[str]] = []
    mutex: ClassVar[threading.Lock] = threading.Lock()

    @staticmethod
    def bulk(value: str) -> bytes:
        encoded = value.encode()
        return b"$" + str(len(encoded)).encode() + b"\r\n" + encoded + b"\r\n"

    def set_fixture_value(self, args: list[str]) -> bytes:
        assert args[1] == CACHE_KEY or args[1].startswith("briareus:v1:services:fixture:")
        if ":lease:" in args[1]:
            assert args[3:] == ["EX", "20"]
        if args[1] == CACHE_KEY:
            assert args[3:] == ["EX", "30"]
        self.values[args[1]] = args[2]
        return b"+OK\r\n"

    def handle(self) -> None:
        authenticated = False
        while line := self.rfile.readline():
            assert line.startswith(b"*")
            args = []
            for _ in range(int(line[1:])):
                count = self.rfile.readline()
                assert count.startswith(b"$")
                args.append(self.rfile.read(int(count[1:])).decode())
                assert self.rfile.read(2) == b"\r\n"
            with self.mutex:
                if args == ["AUTH", "default", TOKEN]:
                    authenticated = True
                    answer = b"+OK\r\n"
                elif not authenticated:
                    answer = b"-NOAUTH\r\n"
                elif args[0] == "GET":
                    key = args[1]
                    self.reads.append(key)
                    value = self.values.get(key)
                    answer = b"$-1\r\n" if value is None else self.bulk(value)
                elif args[:2] == ["CLIENT", "SETINFO"]:
                    answer = b"+OK\r\n"
                elif args[0] == "SET":
                    answer = self.set_fixture_value(args)
                elif args[0] == "DEL":
                    answer = b":1\r\n" if self.values.pop(args[1], None) is not None else b":0\r\n"
                elif args[0] == "SCAN":
                    keys = [key for key in self.values if fnmatch.fnmatch(key, args[3])]
                    answer = b"*2\r\n$1\r\n0\r\n*" + str(len(keys)).encode() + b"\r\n"
                    answer += b"".join(self.bulk(key) for key in keys)
                else:
                    raise AssertionError(args)
            self.wfile.write(answer)


class Panel(BaseHTTPRequestHandler):
    events: ClassVar[list[dict[str, Any]]] = []
    requests = 0
    otlp: ClassVar[dict[str, list[bytes]]] = {name: [] for name in ("traces", "metrics", "logs")}

    def log_message(self, *_: object) -> None:
        pass

    def do_GET(self) -> None:
        assert self.headers["Authorization"] == f"Bearer {TOKEN}"
        assert self.path == "/internal/runtime-settings/terminal"
        type(self).requests += 1
        with Valkey.mutex:
            Valkey.values[CACHE_KEY] = json.dumps(POLICY)
        data = json.dumps(POLICY).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self) -> None:
        if self.path.startswith("/v1/"):
            assert self.headers["Authorization"] == f"Bearer {OTEL_TOKEN}"
            signal = self.path.removeprefix("/v1/")
            self.otlp[signal].append(self.rfile.read(int(self.headers["Content-Length"])))
            self.send_response(200)
            self.send_header("Content-Type", "application/x-protobuf")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        assert self.headers["Authorization"] == f"Bearer {TOKEN}"
        assert self.path == "/internal/events/batch"
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        type(self).events.extend(data["events"])
        self.send_response(204)
        self.end_headers()


async def check(url: str) -> None:
    expected = json.loads((ROOT / "src/tools.json").read_text())
    seen = set()
    async with Client(url + "/mcp", timeout=15, extensions=[SkillsClientExtension()]) as client:
        assert client.server_info.version == "git-a1b2c3d4e5f6"
        tools = await client.list_tools()
        actual = [t.model_dump(by_alias=True, exclude_none=True) for t in tools]
        assert {t["name"] for t in actual} == {t["name"] for t in expected}
        for e, a in zip(expected, actual, strict=True):
            for key, value in e.items():
                assert a.get(key) == value, (e["name"], key, value, a.get(key))

        async def call(
            name: str, args: dict[str, Any] | None = None, error: bool = False
        ) -> dict[str, Any]:
            result = await client.call_tool(name, args or {}, raise_on_error=False)
            assert result.is_error == error, (name, result)
            seen.add(name)
            if not error:
                assert isinstance(result.structured_content, dict), (name, result)
                return result.structured_content
            return {}

        await call("read_project_workflow")
        await call("file_status")
        await call("workspace_list")
        await call("workspace_create", {"workspace_id": "fixture"})
        await call("workspace_info", {"workspace_id": "fixture"})
        await call("file_mkdir", {"path": "projects/fixture/test"})
        path = "projects/fixture/test/a.txt"
        await call("file_write_text", {"path": path, "content": "abc"})
        assert (await call("file_info", {"path": path}))["size_bytes"] == 3
        assert (await call("file_read", {"path": path}))["data_base64"] == "YWJj"
        assert (await call("file_hash", {"path": path}))["sha256"] == hashlib.sha256(
            b"abc"
        ).hexdigest()
        assert (await call("file_list", {"path": "projects/fixture/test"}))["count"] == 1
        await call(
            "file_write",
            {"path": path, "data_base64": base64.b64encode(b"d").decode(), "offset": 3},
        )
        assert (await call("file_read", {"path": path}))["data_base64"] == "YWJjZA=="
        await call("file_copy", {"source": path, "destination": path + ".copy"})
        await call("file_move", {"source": path + ".copy", "destination": path + ".move"})
        await call("file_delete", {"path": path + ".move"})
        await call(
            "file_ingest",
            {"file": {"download_url": "https://127.0.0.1/secret"}, "destination": path + ".ingest"},
            error=True,
        )
        await call("terminal_status")
        status = await call("terminal_status")
        assert status["workspaces"] == 1
        assert (await call("workspace_list"))["workspaces"][0]["workspace_id"] == "fixture"
        assert not (await call("job_list"))["jobs"]
        result = await call(
            "terminal_exec",
            {"workspace_id": "fixture", "command": "printf wire-ok", "timeout_seconds": 100},
        )
        assert (
            result["stdout"] == "wire-ok"
            and result["exit_code"] == 0
            and result["timeout_seconds"] == 10
        ), result
        assert Panel.requests == 0, "cache hit must not fetch the Panel"
        with Valkey.mutex:
            Valkey.values[CACHE_KEY] = json.dumps({**POLICY, "max_exec_timeout_seconds": 7})
        updated = await call("terminal_exec", {"workspace_id": "fixture", "command": "true"})
        assert updated["timeout_seconds"] == 7, updated
        with Valkey.mutex:
            del Valkey.values[CACHE_KEY]
        missed = await call("terminal_exec", {"workspace_id": "fixture", "command": "true"})
        assert missed["timeout_seconds"] == 10 and Panel.requests == 1, missed
        with Valkey.mutex:
            Valkey.values[CACHE_KEY] = "malformed JSON"
        recovered = await call("terminal_exec", {"workspace_id": "fixture", "command": "true"})
        assert recovered["timeout_seconds"] == 10 and Panel.requests == 2, recovered
        job = await call(
            "job_start",
            {
                "workspace_id": "fixture",
                "command": "read line; printf 'received:%s' \"$line\"; sleep 20",
                "interactive": True,
            },
        )
        jid = {"job_id": job["job_id"]}
        await call("job_status", jid)
        await call("job_list", {"workspace_id": "fixture"})
        await call("job_resize", {**jid, "cols": 90, "rows": 24})
        await call("job_write", {**jid, "data": "wire-fixture\n"})
        cursor = 0
        output = ""
        for _ in range(10):
            data = await call("job_read", {**jid, "cursor": cursor, "wait_seconds": 0.5})
            output += data["output"]
            cursor = data["next_cursor"]
            if "received:wire-fixture" in output:
                break
        assert "received:wire-fixture" in output, output
        await call("terminal_exec", {"workspace_id": "fixture", "command": "true"}, error=True)
        assert (await call("job_status", jid))["state"] == "running"
        assert (await call("job_cancel", jid))["state"] == "cancelled"
        await call("job_wait", jid)
        assert (await call("job_delete", jid))["deleted"]
        assert (await call("job_cleanup", {"dry_run": True}))["dry_run"]
        assert (await call("workspace_delete", {"workspace_id": "fixture"}))["deleted"]
        await call("workspace_create", {"workspace_id": "fixture"})
        await call("job_cleanup")
        await call("workspace_delete", {"workspace_id": "fixture"})
        await call("file_info", {"path": "../../outside"}, error=True)
        await call("file_info", {"path": "missing-file"}, error=True)
        await call("file_status", {"unexpected": True}, error=True)
        assert seen == {t["name"] for t in expected}, seen
        resources = await client.list_resources()
        assert any(str(r.uri) == "skill://server-project-workflow/SKILL.md" for r in resources), (
            resources
        )
        resource = await client.read_resource("skill://server-project-workflow/SKILL.md")
        manifest = await client.read_resource("skill://server-project-workflow/_manifest")
        skill_file = resource[0].text.encode()
        entry = json.loads(manifest[0].text)["files"][0]
        assert entry["size"] == len(skill_file)
        assert entry["hash"] == "sha256:" + hashlib.sha256(skill_file).hexdigest()
        assert await client.list_prompts()
        assert await client.get_prompt("project_workflow")
        print("PASS: 29 tool schemas and calls (ingest rejection), resources, prompt, policy")
        print("Skills:", await client.list_skills())
        assert await client.get_skill("skill://server-project-workflow/SKILL.md")
    async with Client(url + "/mcp", timeout=15) as fallback:
        response = await fallback.call_tool("read_project_workflow")
        assert "name: server-project-workflow" in response.content[0].text


def check_telemetry() -> None:
    spans = [
        span
        for body in Panel.otlp["traces"]
        for resource in ExportTraceServiceRequest.FromString(body).resource_spans
        for scope in resource.scope_spans
        for span in scope.spans
    ]
    logs = [
        record
        for body in Panel.otlp["logs"]
        for resource in ExportLogsServiceRequest.FromString(body).resource_logs
        for scope in resource.scope_logs
        for record in scope.log_records
    ]
    metrics = {
        metric.name
        for body in Panel.otlp["metrics"]
        for resource in ExportMetricsServiceRequest.FromString(body).resource_metrics
        for scope in resource.scope_metrics
        for metric in scope.metrics
    }
    rejected = [
        span
        for span in spans
        if any(
            a.key == "mcp.outcome" and a.value.string_value == "caller_rejected"
            for a in span.attributes
        )
    ]
    assert rejected and all(span.status.code == 0 for span in rejected), rejected
    assert any(span.status.code == 2 for span in spans)
    assert any(log.severity_text == "WARNING" for log in logs)
    assert any(log.severity_text == "ERROR" for log in logs)
    assert {"mcp.tool.calls", "mcp.tool.errors", "mcp.tool.rejections"} <= metrics
    assert any(log.trace_id == span.trace_id for log in logs for span in rejected)
    assert all(b"wire-fixture" not in body for bodies in Panel.otlp.values() for body in bodies)
    print("PASS: OTLP traces, metrics, WARN rejection, ERROR failure and trace correlation")


def main() -> None:
    panel = ThreadingHTTPServer(("127.0.0.1", 0), Panel)
    thread = threading.Thread(target=panel.serve_forever, daemon=True)
    thread.start()
    cache = socketserver.ThreadingTCPServer(("127.0.0.1", 0), Valkey)
    cache.daemon_threads = True
    Valkey.values[CACHE_KEY] = json.dumps(POLICY)
    cache_thread = threading.Thread(target=cache.serve_forever, daemon=True)
    cache_thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="server-rust-wire-") as directory:
            with socket.socket() as sock:
                sock.bind(("127.0.0.1", 0))
                port = sock.getsockname()[1]
            url = f"http://127.0.0.1:{port}"
            env = {
                "PATH": os.environ["PATH"],
                "SERVER_MOUNT_PATH": directory + "/workspace",
                "TERMINAL_HOME": directory + "/home",
                "TERMINAL_CACHE_ROOT": directory + "/cache",
                "BRIAREUS_SERVICE_TOKEN": TOKEN,
                "CONTROL_PANEL_URL": f"http://127.0.0.1:{panel.server_port}",
                "DEPLOYMENT_ENVIRONMENT": "fixture",
                "BIND_HOST": "127.0.0.1",
                "PORT": str(port),
                "RUST_MCP_AUDIT_ENABLED": "true",
                "RUST_MCP_DISCOVERY_ENABLED": "true",
                "VALKEY_URL": f"redis://127.0.0.1:{cache.server_address[1]}/0",
                "VALKEY_USERNAME": "default",
                "VALKEY_PASSWORD": TOKEN,
                "OTEL_ENDPOINT": f"http://127.0.0.1:{panel.server_port}",
                "OTEL_BEARER_TOKEN": OTEL_TOKEN,
                "OTEL_METRIC_EXPORT_INTERVAL_MS": "1000",
                "SOURCE_COMMIT": "A1B2C3D4E5F6A7B8",
                "TERMINAL_AUTO_CLEANUP_ENABLED": "false",
            }
            with tempfile.TemporaryFile() as logs:
                proc = subprocess.Popen(
                    [
                        os.environ.get(
                            "BRIAREUS_TEST_SERVER_BINARY",
                            str(ROOT / "target/debug/briareus-server"),
                        )
                    ],
                    env=env,
                    stdout=logs,
                    stderr=logs,
                )
                try:
                    import time

                    with httpx.Client(trust_env=False) as http:
                        for _ in range(100):
                            if proc.poll() is not None:
                                raise RuntimeError("native Server exited")
                            try:
                                if http.get(url + "/health", timeout=0.25).status_code == 200:
                                    break
                            except httpx.TransportError:
                                pass
                            time.sleep(0.05)
                        else:
                            raise RuntimeError("native Server not ready")
                        assert http.get(url + "/health/discovery").json()["ready"]
                    with Valkey.mutex:
                        inventory = Valkey.values["briareus:v1:services:fixture:inventory:server"]
                        assert json.loads(inventory) == {
                            "id": "server",
                            "name": "Server",
                            "group": "infrastructure",
                        }
                        assert any(":lease:server:" in key for key in Valkey.values)
                    asyncio.run(check(url))
                    # Keep the actual Control Panel consumer check, now through
                    # the Rust admin router rather than the retired Python adapter.
                    subprocess.run(
                        [
                            "cargo",
                            "test",
                            "--locked",
                            "--manifest-path",
                            str(ROOT.parent.parent / "control-panel/api/Cargo.toml"),
                            "--lib",
                            "acceptance::server_panel_wire",
                            "--",
                            "--ignored",
                            "--exact",
                        ],
                        env={
                            **os.environ,
                            "BRIAREUS_TEST_SERVER_FIXTURE_ORIGIN": url,
                            "BRIAREUS_TEST_SERVER_FIXTURE_CACHE_PORT": str(cache.server_address[1]),
                        },
                        check=True,
                        timeout=300,
                    )
                finally:
                    proc.terminate()
                    try:
                        proc.wait(timeout=8)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait()
                    logs.seek(0)
                    print(logs.read().decode(errors="replace")[-4000:])
            assert proc.returncode == 0, proc.returncode
            assert Panel.requests == 2, Panel.requests
            with Valkey.mutex:
                assert CACHE_KEY in Valkey.reads
                assert not any(":lease:server:" in key for key in Valkey.values)
            print("PASS: policy cache hit/update/miss/malformed JSON, discovery lease/withdrawal")
            assert len(Panel.events) >= 29, len(Panel.events)
            assert "wire-fixture" not in json.dumps(Panel.events)
            assert "printf wire-ok" not in json.dumps(Panel.events)
            info = next(
                e for e in Panel.events if e["tool"] == "file_info" and e["status"] == "success"
            )
            assert json.loads(info["arguments_json"])["path"] == "projects/fixture/test/a.txt"
            assert json.loads(info["result_json"])["size_bytes"] == 3
            assert info["request_id"]
            stdin = next(e for e in Panel.events if e["tool"] == "job_write")
            assert json.loads(stdin["arguments_json"])["data_chars"] == len("wire-fixture\n")
            assert json.loads(stdin["arguments_json"])["job_id"]
            print(f"PASS: {len(Panel.events)} audit events delivered, no terminal input leaked")
            check_telemetry()
    finally:
        cache.shutdown()
        cache.server_close()
        cache_thread.join()
        panel.shutdown()
        panel.server_close()
        thread.join()


if __name__ == "__main__":
    main()
