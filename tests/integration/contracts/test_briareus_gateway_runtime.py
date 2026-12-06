"""Start real Gateway/API entrypoints on isolated loopback sockets, without Docker."""

from __future__ import annotations

import asyncio
import base64
import hashlib
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from collections.abc import Iterator
from contextlib import AbstractContextManager, ExitStack, contextmanager
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlencode, urlsplit

import httpx
import jwt
from cryptography.fernet import Fernet
from fastmcp import Client
from fastmcp.client.transports import StreamableHttpTransport
from machine_assertion_fixture import MachineAssertionFixture
from websockets.sync.client import connect
from zitadel_test_support import ZitadelTokenFixture

ROOT = Path(__file__).resolve().parents[3]
SERVICE_TOKEN = "synthetic-runtime-service-token"
PROVISIONER = "synthetic-runtime-provisioner"
PANEL_CLIENT = "registered-public-client"
RESOURCE_CLIENT = "runtime-resource"
API_BINARY = Path(
    os.environ.get("BRIAREUS_TEST_API_BINARY")
    or ROOT / "services/control-panel/api/target/debug/briareus-control-panel-api"
)


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def base_url(port: int) -> str:
    return f"http://127.0.0.1:{port}"


class RuntimeAuthority(ZitadelTokenFixture):
    def __init__(self) -> None:
        super().__init__()
        self.machine = MachineAssertionFixture(RESOURCE_CLIENT)
        self.role_exists = False
        self.creates = 0
        self.lookups = 0
        self.provisioning_status = 200
        self.opaque_token = "synthetic-opaque-user"
        self.authorization: dict[str, list[str]] = {}
        self.browser_callback = ""
        self.code_exchanges = 0
        self.refresh_exchanges = 0
        self.refresh_token = "synthetic-user-refresh"
        self.last_access_token = ""
        fixture = self
        # Reuse the real test provider's discovery, JWKS and signed-token factory.
        parent = self.server.RequestHandlerClass

        class Handler(parent):  # type: ignore[valid-type,misc]
            def reply(self, status: int, data: object) -> None:
                body = json.dumps(data).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self) -> None:
                target = urlsplit(self.path)
                if target.path != "/authorize":
                    super().do_GET()
                    return
                query = parse_qs(target.query)
                if (
                    not fixture.browser_callback
                    or query.get("redirect_uri") != [fixture.browser_callback]
                    or query.get("client_id") != [PANEL_CLIENT]
                    or query.get("response_type") != ["code"]
                    or query.get("code_challenge_method") != ["S256"]
                    or not query.get("state")
                    or not query.get("nonce")
                ):
                    self.reply(400, {})
                    return
                fixture.authorization = query
                callback = urlencode(
                    {
                        "code": "synthetic-browser-code",
                        "state": query["state"][0],
                        "iss": fixture.settings.issuer_url,
                    }
                )
                self.send_response(303)
                self.send_header("Location", fixture.browser_callback + "?" + callback)
                self.send_header("Cache-Control", "no-store")
                self.end_headers()

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(length)
                if self.path == "/introspect":
                    fixture.introspection_requests += 1
                    data = {k: v[0] for k, v in parse_qs(raw.decode()).items() if len(v) == 1}
                    if not fixture.machine.accept(
                        data, fixture.settings.issuer_url, self.headers.get("Authorization")
                    ):
                        self.reply(401, {})
                        return
                    token = [data.get("token", "")]
                    payload = {"active": False}
                    if token == [fixture.opaque_token]:
                        payload = fixture.introspection_payload
                    elif fixture.last_access_token and token == [fixture.last_access_token]:
                        payload = jwt.decode(
                            token[0],
                            fixture.key.public_key(),
                            algorithms=["RS256"],
                            audience=fixture.settings.audience,
                            issuer=fixture.settings.issuer_url,
                        )
                        payload["active"] = True
                    self.reply(fixture.introspection_status, payload)
                    return
                if self.path == "/token":
                    self.reply(*fixture.exchange(raw, self.headers.get("Authorization")))
                    return
                if self.headers.get("Authorization") != "Bearer " + PROVISIONER:
                    self.reply(403, {})
                    return
                if fixture.provisioning_status != 200:
                    self.reply(fixture.provisioning_status, {})
                    return
                project = fixture.settings.audience
                body = json.loads(raw)
                if self.path.endswith("/ListProjectRoles") and body == {
                    "projectId": project,
                    "filters": [
                        {"roleKeyFilter": {"key": "access", "method": "TEXT_FILTER_METHOD_EQUALS"}}
                    ],
                }:
                    fixture.lookups += 1
                    self.reply(
                        200,
                        {
                            "projectRoles": [{"projectId": project, "key": "access"}]
                            if fixture.role_exists
                            else []
                        },
                    )
                elif self.path.endswith("/AddProjectRole") and body == {
                    "projectId": project,
                    "roleKey": "access",
                    "displayName": "Access",
                    "group": "Nodes",
                }:
                    fixture.creates += 1
                    fixture.role_exists = True
                    self.reply(200, {"creationDate": "2026-11-01T00:00:00Z"})
                else:
                    self.reply(400, {})

        self.server.RequestHandlerClass = Handler

    def exchange(self, raw: bytes, authorization: str | None) -> tuple[int, dict[str, object]]:
        form = parse_qs(raw.decode())
        if (
            authorization is not None
            or form.get("client_id") != [PANEL_CLIENT]
            or "client_secret" in form
        ):
            return (401, {"error": "invalid_client"})
        grant = form.get("grant_type")
        if grant == ["authorization_code"]:
            verifier = form.get("code_verifier", [""])[0]
            challenge = (
                base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest())
                .decode()
                .rstrip("=")
            )
            if (
                form.get("code") != ["synthetic-browser-code"]
                or self.code_exchanges
                or [challenge] != self.authorization.get("code_challenge")
                or (form.get("redirect_uri") != self.authorization.get("redirect_uri"))
            ):
                return (400, {"error": "invalid_grant"})
            self.code_exchanges += 1
            lifetime = 30
        elif grant == ["refresh_token"]:
            if form.get("refresh_token") != [self.refresh_token]:
                return (400, {"error": "invalid_grant"})
            self.refresh_exchanges += 1
            self.refresh_token = f"synthetic-rotated-refresh-{self.refresh_exchanges}"
            lifetime = 300
        else:
            return (400, {"error": "unsupported_grant_type"})
        now = int(time.time())
        access = self.token({"client_id": PANEL_CLIENT, "iat": now, "exp": now + lifetime})
        self.last_access_token = access
        result: dict[str, object] = {
            "access_token": access,
            "refresh_token": self.refresh_token,
            "token_type": "Bearer",
            "expires_in": lifetime,
        }
        if grant == ["authorization_code"]:
            result["id_token"] = jwt.encode(
                {
                    "iss": self.settings.issuer_url,
                    # ZITADEL issues the ID token for all application clients
                    # in the project, plus the project ID. The requesting
                    # client is separately signed in azp.
                    "aud": [PANEL_CLIENT, RESOURCE_CLIENT, self.settings.audience],
                    "azp": PANEL_CLIENT,
                    "sub": "user-1",
                    "iat": now,
                    "exp": now + 300,
                    "nonce": self.authorization["nonce"][0],
                    "locale": "ru",
                    "at_hash": base64.urlsafe_b64encode(
                        hashlib.sha256(access.encode()).digest()[:16]
                    )
                    .decode()
                    .rstrip("="),
                },
                self.key,
                algorithm="RS256",
                headers={"kid": self.kid},
            )
        return (200, result)


def fixture_env(directory: Path, cache_port: int) -> dict[str, str]:
    # Do not inherit runtime credentials, proxy variables or ambient dotenv data.
    env = {
        key: os.environ[key] for key in ("PATH", "SYSTEMROOT", "TEMP", "TMP") if key in os.environ
    }
    env.update(
        {
            "PYTHONPATH": os.pathsep.join(str(Path(p).resolve()) for p in sys.path if p),
            "PYTHONUNBUFFERED": "1",
            "HOME": str(directory),
            "DEPLOYMENT_ENVIRONMENT": "test",
            "BRIAREUS_SERVICE_TOKEN": SERVICE_TOKEN,
            "VALKEY_URL": f"redis://127.0.0.1:{cache_port}/0",
            "VALKEY_PASSWORD": "synthetic-cache-password",
            "VALKEY_NAMESPACE": "briareus:runtime-test",
            "SERVER_MOUNT_PATH": str(directory / "workspace"),
        }
    )
    return env


@contextmanager
def process(
    command: list[str], env: dict[str, str], port: int
) -> Iterator[subprocess.Popen[bytes]]:
    with tempfile.TemporaryFile() as log:
        child = subprocess.Popen(
            command,
            cwd=ROOT,
            env=env,
            stdout=log,
            stderr=subprocess.STDOUT,
        )
        try:
            with httpx.Client(timeout=0.5, trust_env=False) as client:
                deadline = time.monotonic() + 20
                while time.monotonic() < deadline:
                    if child.poll() is not None:
                        break
                    try:
                        if client.get(base_url(port) + "/health").status_code == 200:
                            break
                    except httpx.HTTPError:
                        pass
                    time.sleep(0.05)
                else:
                    raise AssertionError("Native runtime readiness timed out")
                if child.poll() is not None:
                    log.seek(0)
                    raise AssertionError(log.read()[-6000:].decode(errors="replace"))
            yield child
        except BaseException:
            log.seek(0)
            print(log.read()[-6000:].decode(errors="replace"), file=sys.stderr)
            raise
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait(timeout=5)


@contextmanager
def built_panel() -> Iterator[str]:
    """Serve the actual built SPA in connected mode, only on loopback."""
    dist = ROOT / "services/control-panel/ui/dist"
    if not (dist / "index.html").is_file():
        raise AssertionError("Build Control Panel UI before browser acceptance")

    class PanelHandler(SimpleHTTPRequestHandler):
        def do_GET(self) -> None:
            if self.path == "/runtime-config.js":
                content = b"window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__ = {preview:false};"
                self.send_response(200)
                self.send_header("Content-Type", "application/javascript")
                self.send_header("Content-Length", str(len(content)))
                self.end_headers()
                self.wfile.write(content)
            else:
                super().do_GET()

        def log_message(self, format_string: str, *args: object) -> None:
            del format_string, args

    server = ThreadingHTTPServer(("127.0.0.1", 0), partial(PanelHandler, directory=str(dist)))
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield base_url(server.server_port)
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


@unittest.skipUnless(
    os.environ.get("BRIAREUS_TEST_GATEWAY_BINARY")
    or (ROOT / "services/gateway/target/debug/briareus-gateway").is_file(),
    "Native Gateway must be built (mandatory in the Rust Gateway workflow)",
)
class GatewayRuntimeContracts(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory(prefix="briareus-native-runtime-")
        self.addCleanup(self.directory.cleanup)
        self.provider = RuntimeAuthority()
        self.addCleanup(self.provider.close)
        self.gateway_port = free_port()
        self.api_port = free_port()
        # Reserve an unavailable cache port: this exercises actual degraded-mode
        # behavior, not a simulated successful Valkey server.
        self.cache_socket = socket.socket()
        self.cache_socket.bind(("127.0.0.1", 0))
        self.addCleanup(self.cache_socket.close)
        self.root = Path(self.directory.name)
        self.common = fixture_env(self.root, self.cache_socket.getsockname()[1])
        self.api_env = {
            **self.common,
            "CONTROL_PANEL_DATABASE_BACKEND": "sqlite",
            "CONTROL_PANEL_SQLITE_PATH": str(self.root / "api.sqlite3"),
            "CONTROL_PANEL_ENCRYPTION_KEY": Fernet.generate_key().decode(),
        }
        source = self.provider.settings
        self.gateway_env = {
            **self.common,
            "CONTROL_PANEL_URL": base_url(self.api_port),
            "SERVICE_URL_GATEWAY": base_url(self.gateway_port),
            "BRIAREUS_NODE_ID": source.node_id,
            "OIDC_ISSUER_URL": source.issuer_url,
            "OIDC_AUDIENCE": source.audience,
            "OIDC_ROLES_ORGANIZATION_ID": source.roles_organization_id,
            "OIDC_CLIENT_ID": PANEL_CLIENT,
            "OIDC_PROVISIONING_TOKEN": PROVISIONER,
        }

    def gateway(
        self, mode: str = "jwt", *, ui_url: str = "http://127.0.0.1:1"
    ) -> AbstractContextManager[subprocess.Popen[bytes]]:
        env = dict(self.gateway_env)
        env["OIDC_TOKEN_VERIFICATION"] = mode
        if mode == "introspection":
            env.update(
                {
                    "MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL": self.provider.machine.credential,
                }
            )
        binary = os.environ.get("BRIAREUS_TEST_GATEWAY_BINARY") or str(
            ROOT / "services/gateway/target/debug/briareus-gateway"
        )
        env.update(
            {
                "GATEWAY_TEST_MODE": "true",
                "BIND_HOST": "127.0.0.1",
                "PORT": str(self.gateway_port),
                "CONTROL_PANEL_UI_URL": ui_url,
            }
        )
        command = [binary]
        return process(command, env, self.gateway_port)

    def api(self) -> AbstractContextManager[subprocess.Popen[bytes]]:
        self.assertFalse(any(k.startswith("OIDC_") for k in self.api_env))
        self.assertTrue(API_BINARY.is_file(), "Build the native Control Panel API")
        env = {
            **self.api_env,
            "CONTROL_PANEL_TEST_GATEWAY_ORIGIN": base_url(self.gateway_port),
            "BIND_HOST": "127.0.0.1",
            "PORT": str(self.api_port),
        }
        return process([str(API_BINARY)], env, self.api_port)

    def assert_identity(self, caller: httpx.Client, token: str) -> None:
        result = caller.get("/api/identity", headers={"Authorization": "Bearer " + token})
        self.assertEqual(result.status_code, 200)
        self.assertEqual(result.json()["subject"], "user-1")

    def assert_websocket(self, token: str) -> None:
        with connect(
            f"ws://127.0.0.1:{self.gateway_port}/api/realtime",
            origin=base_url(self.gateway_port),
            subprotocols=["briareus.v1", "bearer." + token],
            open_timeout=5,
            close_timeout=2,
            proxy=None,
        ) as ws:
            self.assertEqual(json.loads(ws.recv(timeout=5))["type"], "ready")
            ws.send('{"type":"ping"}')
            self.assertEqual(json.loads(ws.recv(timeout=5))["type"], "pong")

    def assert_jwt_routes(self, public: httpx.Client, token: str) -> None:
        config = public.get("/api/identity/config")
        self.assertEqual(config.status_code, 404)
        self.assertEqual(public.get("/api/identity/session").status_code, 401)
        self.assert_identity(public, token)
        self.assertEqual(public.get("/api/identity").status_code, 401)
        for headers in (
            {"X-Briareus-Principal": "forged"},
            {"Authorization": "Bearer " + SERVICE_TOKEN},
        ):
            self.assertEqual(public.get("/api/identity", headers=headers).status_code, 401)
        bootstrap = public.get("/api/bootstrap", headers={"Authorization": "Bearer " + token})
        self.assertEqual(bootstrap.status_code, 200)
        self.assertEqual(bootstrap.json()["node"]["id"], "access")
        self.assert_websocket(token)

    def test_native_jwt_runtime_recovers_after_gateway_restart(self) -> None:
        token = self.provider.token()
        headers = {"Authorization": "Bearer " + token}
        with (
            ExitStack() as api_stack,
            httpx.Client(
                base_url=base_url(self.gateway_port), timeout=12, trust_env=False
            ) as public,
            httpx.Client(base_url=base_url(self.api_port), timeout=12, trust_env=False) as direct,
        ):
            with self.gateway():
                api_process = api_stack.enter_context(self.api())
                self.assert_jwt_routes(public, token)
            # API stays alive when its sole identity authority is unavailable.
            self.assertIsNone(api_process.poll())
            self.assertEqual(direct.get("/health").status_code, 200)
            self.assertEqual(direct.get("/admin/api/identity", headers=headers).status_code, 503)
            with self.gateway():
                self.assert_identity(public, token)
                self.assert_websocket(token)
                self.assertIsNone(api_process.poll())
                # Restart API against the same isolated SQLite database.
                api_stack.close()
                api_stack.enter_context(self.api())
                self.assert_identity(public, token)
        self.assertTrue((self.root / "api.sqlite3").is_file())
        self.assertEqual((self.provider.lookups, self.provider.creates), (2, 1))

    def test_running_api_uses_new_public_origin_after_gateway_restart(self) -> None:
        token = self.provider.token()
        headers = {"Authorization": "Bearer " + token}
        old_origin = base_url(self.gateway_port)
        new_origin = f"http://localhost:{self.gateway_port}"
        with ExitStack() as api_stack:
            with self.gateway():
                api_process = api_stack.enter_context(self.api())
                self.assert_websocket(token)
            self.gateway_env["SERVICE_URL_GATEWAY"] = new_origin
            with (
                self.gateway(),
                httpx.Client(base_url=new_origin, timeout=12, trust_env=False) as public,
            ):
                bootstrap = public.get("/api/bootstrap", headers=headers)
                self.assertEqual(bootstrap.status_code, 200)
                with connect(
                    f"ws://localhost:{self.gateway_port}/api/realtime",
                    origin=new_origin,
                    subprotocols=["briareus.v1", "bearer." + token],
                    open_timeout=5,
                    close_timeout=2,
                    proxy=None,
                ) as ws:
                    self.assertEqual(json.loads(ws.recv(timeout=5))["type"], "ready")
                    ws.send('{"type":"ping"}')
                    self.assertEqual(json.loads(ws.recv(timeout=5))["type"], "pong")
                self.assertEqual(bootstrap.json()["node"]["origin"], new_origin)
                # The API itself must reject the obsolete Origin, not only
                # rely on the public Gateway's exact Host/Origin checks.
                with httpx.Client(
                    base_url=base_url(self.api_port), timeout=12, trust_env=False
                ) as direct:
                    self.assertEqual(
                        direct.delete(
                            "/admin/api/calls", headers={**headers, "Origin": old_origin}
                        ).status_code,
                        403,
                    )
                    self.assertEqual(
                        direct.delete(
                            "/admin/api/calls", headers={**headers, "Origin": new_origin}
                        ).status_code,
                        200,
                    )
                self.assertIsNone(api_process.poll())

    def configure_introspection(self) -> None:
        now = int(time.time())
        source = self.provider.settings
        self.provider.introspection_payload = {
            "active": True,
            "iss": source.issuer_url,
            "aud": source.audience,
            "sub": "user-1",
            "client_id": "registered-external-mcp-client",
            "exp": now + 120,
            "iat": now - 1,
            source.roles_claim_path[0]: {
                "access": {source.roles_organization_id: "example.test"},
            },
        }

    def test_native_introspection_runtime_and_provider_failure(self) -> None:
        self.configure_introspection()
        with (
            self.gateway("introspection"),
            self.api(),
            httpx.Client(
                base_url=base_url(self.gateway_port),
                timeout=12,
                trust_env=False,
            ) as public,
        ):
            self.assert_identity(public, self.provider.opaque_token)
            self.assert_websocket(self.provider.opaque_token)
            self.assertEqual(self.provider.introspection_requests, 1)
            self.assertEqual(
                public.get(
                    "/api/identity", headers={"Authorization": "Bearer invalid-opaque"}
                ).status_code,
                401,
            )
            self.provider.introspection_status = 503
            self.assertEqual(
                public.get(
                    "/api/identity", headers={"Authorization": "Bearer fresh-opaque"}
                ).status_code,
                503,
            )

    @unittest.skipUnless(
        os.environ.get("BRIAREUS_TEST_GITLAB_BINARY")
        or (ROOT / "services/hands/svc/gitlab/target/debug/briareus-gitlab").is_file(),
        "Native GitLab Hand must be built (mandatory in the Rust Gateway workflow)",
    )
    def test_native_hand_relay_records_invocation_in_real_panel(self) -> None:
        self.configure_introspection()
        hand_port = free_port()
        hand_origin = base_url(hand_port)
        self.gateway_env["GATEWAY_TEST_TARGETS_JSON"] = json.dumps({"gitlab": hand_origin})
        # Use the isolated test-mode static route; the independent discovery
        # contract exercises leases, while Panel stays in cache-degraded mode.
        self.gateway_env.pop("VALKEY_PASSWORD")
        binary = os.environ.get("BRIAREUS_TEST_GITLAB_BINARY") or str(
            ROOT / "services/hands/svc/gitlab/target/debug/briareus-gitlab"
        )
        hand_env = {
            **self.common,
            "BIND_HOST": "127.0.0.1",
            "PORT": str(hand_port),
            "CONTROL_PANEL_URL": base_url(self.api_port),
            "RUST_MCP_DISCOVERY_ENABLED": "false",
            "RUST_MCP_AUDIT_ENABLED": "true",
            "WORKSPACE_ROOT": str(self.root / "workspace"),
        }
        token = self.provider.opaque_token
        endpoint = base_url(self.gateway_port) + "/svc/gitlab/mcp"

        async def invoke() -> None:
            async with Client(
                StreamableHttpTransport(endpoint, headers={"Authorization": "Bearer " + token}),
                timeout=10,
            ) as relay:
                self.assertEqual(relay.protocol_version, "2026-07-28")
                tools = await relay.list_tools()
                self.assertIn("read_project_workflow", {tool.name for tool in tools})
                result = await relay.call_tool("read_project_workflow", {})
                self.assertFalse(result.is_error)
                self.assertTrue(result.content)

        with (
            self.gateway("introspection"),
            self.api(),
            process([binary, "--local"], hand_env, hand_port),
            httpx.Client(timeout=12, trust_env=False) as http,
        ):
            self.assertEqual(http.post(endpoint, json={}).status_code, 401)
            asyncio.run(invoke())
            audit_url = base_url(self.api_port) + "/internal/events/recent"
            self.assertEqual(http.get(audit_url).status_code, 401)
            deadline = time.monotonic() + 8
            events = []
            while time.monotonic() < deadline:
                response = http.get(audit_url, headers={"Authorization": "Bearer " + SERVICE_TOKEN})
                self.assertEqual(response.status_code, 200)
                events = response.json()["events"]
                if events:
                    break
                time.sleep(0.05)
            self.assertEqual(len(events), 1)
            event = events[0]
            self.assertEqual(event["module"], "gitlab")
            self.assertEqual(event["tool"], "read_project_workflow")
            self.assertEqual(event["status"], "success")
            self.assertEqual(
                json.loads(event["arguments_json"]),
                {
                    "detail": "Rust Hand arguments omitted from audit",
                },
            )
            self.assertEqual(
                json.loads(event["result_json"]),
                {
                    "detail": "Rust Hand result omitted from audit",
                },
            )
            self.assertNotIn(token, json.dumps(event))
            self.assertNotIn(SERVICE_TOKEN, json.dumps(event))
            self.assertEqual(self.provider.introspection_requests, 1)

    def test_browser_session_code_refresh_private_ticket_csrf_and_logout(self) -> None:
        origin = base_url(self.gateway_port)
        with (
            self.gateway("introspection"),
            self.api(),
            httpx.Client(base_url=origin, timeout=12, trust_env=False) as browser,
            httpx.Client(base_url=origin, timeout=12, trust_env=False) as other,
        ):
            login = browser.get("/api/identity/login", params={"return_to": "/admin/#overview"})
            self.assertEqual(login.status_code, 303)
            authorization = parse_qs(urlsplit(login.headers["location"]).query)
            self.assertEqual(authorization["client_id"], [PANEL_CLIENT])
            self.assertEqual(authorization["code_challenge_method"], ["S256"])
            self.assertEqual(authorization["redirect_uri"], [origin + "/admin/"])
            self.provider.authorization = authorization
            callback = {"code": "synthetic-browser-code", "state": authorization["state"][0]}
            self.assertIn(
                "identity_error",
                other.get("/admin/", params=callback).headers["location"],
            )
            self.assertEqual(self.provider.code_exchanges, 0)
            result = browser.get("/admin/", params=callback)
            self.assertEqual(result.status_code, 303)
            self.assertEqual(result.headers["location"], "/admin/#overview")
            self.assertIn("HttpOnly", result.headers["set-cookie"])
            self.assertEqual(self.provider.code_exchanges, 1)
            session = browser.get("/api/identity/session")
            self.assertEqual(session.status_code, 200)
            self.assertEqual(session.json()["subject"], "user-1")
            self.assertEqual(session.json()["locale"], "ru")
            self.assertEqual(self.provider.refresh_exchanges, 1)
            self.assertNotIn(self.provider.last_access_token, session.text)
            self.assertNotIn(self.provider.refresh_token, session.text)
            csrf = session.json()["csrf_token"]
            self.assertRegex(csrf, r"^[A-Za-z0-9_-]{43}$")
            context = {"X-Briareus-CSRF": csrf}
            mutation = {"Origin": origin, **context}
            self.assertEqual(browser.get("/api/identity", headers=context).status_code, 200)
            self.assertEqual(browser.get("/api/bootstrap", headers=context).status_code, 200)
            self.assertEqual(browser.get("/api/identity").status_code, 409)
            self.assertEqual(other.get("/api/identity", headers=context).status_code, 401)
            self.assertEqual(browser.post("/api/identity/logout").status_code, 403)
            self.assertEqual(
                browser.delete("/api/calls", headers={"Origin": origin}).status_code, 403
            )
            self.assertEqual(
                browser.delete(
                    "/api/calls", headers={**context, "Origin": "https://other.invalid"}
                ).status_code,
                403,
            )
            stale = {"Origin": origin, "X-Briareus-CSRF": "z" * 43}
            denied = browser.delete("/api/calls", headers=stale)
            self.assertEqual(denied.status_code, 409)
            self.assertEqual(denied.headers["X-Briareus-Session-Changed"], "1")
            self.assertEqual(browser.post("/api/identity/logout", headers=stale).status_code, 409)
            self.assertEqual(browser.get("/api/identity/session").status_code, 200)
            self.assertEqual(browser.delete("/api/calls", headers=mutation).status_code, 200)
            telemetry_batch = {"events": [{
                "id": "fixture", "name": "app.start", "level": "info",
                "occurredAt": "2026-01-01T00:00:00Z", "route": "dashboard",
            }]}
            self.assertEqual(other.post("/api/telemetry", json=telemetry_batch,
                                        headers=mutation).status_code, 401)
            self.assertEqual(browser.post("/api/telemetry", json=telemetry_batch,
                                          headers={"Origin": origin}).status_code, 403)
            self.assertEqual(browser.post("/api/telemetry", json=telemetry_batch,
                                          headers=stale).status_code, 409)
            self.assertEqual(
                browser.post(
                    "/api/telemetry", json=telemetry_batch,
                    headers={**context, "Origin": "https://other.invalid"},
                ).status_code,
                403,
            )
            accepted = browser.post("/api/telemetry", json=telemetry_batch, headers=mutation)
            self.assertEqual(accepted.status_code, 200)
            self.assertEqual(accepted.json()["accepted"], 1)
            self.assertEqual(
                browser.get(
                    "/api/identity",
                    headers={"Authorization": "Bearer briareus-session." + "a" * 43},
                ).status_code,
                401,
            )
            cookie = browser.cookies.get("briareus-local-session")
            self.assertIsNotNone(cookie)
            cookie_header = {"Cookie": f"briareus-local-session={cookie}"}
            from websockets.exceptions import ConnectionClosedError, InvalidStatus

            ws_url = f"ws://127.0.0.1:{self.gateway_port}/api/realtime"
            with (
                self.assertRaises(InvalidStatus),
                connect(
                    ws_url,
                    origin=origin,
                    subprotocols=["briareus.v1", "session." + "z" * 43],
                    additional_headers=cookie_header,
                    open_timeout=5,
                    close_timeout=2,
                    proxy=None,
                ),
            ):
                self.fail("stale browser session accepted")
            with (
                other.stream(
                    "GET",
                    "/api/calls/stream",
                    headers={**cookie_header, **context, "Accept": "text/event-stream"},
                ) as stream,
                connect(
                    ws_url,
                    origin=origin,
                    subprotocols=["briareus.v1", "session." + csrf],
                    additional_headers=cookie_header,
                    open_timeout=5,
                    close_timeout=2,
                    proxy=None,
                ) as ws,
            ):
                self.assertEqual(stream.status_code, 200)
                lines = stream.iter_lines()
                self.assertEqual(next(lines), ": keepalive")
                self.assertEqual(json.loads(ws.recv(timeout=5))["type"], "ready")
                ws.send('{"type":"ping"}')
                self.assertEqual(json.loads(ws.recv(timeout=5))["type"], "pong")
                self.assertEqual(
                    browser.post("/api/identity/logout", headers=mutation).status_code, 204
                )
                with self.assertRaises(ConnectionClosedError):
                    ws.recv(timeout=5)
                self.assertEqual(ws.close_code, 4401)
                # The Gateway must stop the SSE transport, not just wait for token expiry.
                self.assertTrue(all(not line for line in lines))
            self.assertEqual(browser.get("/api/identity/session").status_code, 401)
            self.assertEqual(browser.post("/api/telemetry", json=telemetry_batch,
                                          headers=mutation).status_code, 401)
            self.assertEqual(
                browser.get("/api/identity", headers={**cookie_header, **context}).status_code, 401
            )
            self.assertEqual(self.provider.refresh_exchanges, 1)
            self.assertIn(
                "identity_error",
                browser.get("/admin/", params=callback).headers["location"],
            )
            self.assertEqual(self.provider.code_exchanges, 1)

    @unittest.skipUnless(
        os.environ.get("BRIAREUS_TEST_GATEWAY_BINARY")
        and os.environ.get("BRIAREUS_TEST_PANEL_BROWSER") == "1",
        "explicit isolated browser acceptance",
    )
    def test_built_panel_in_chromium_has_no_browser_oidc_client(self) -> None:
        from playwright.sync_api import expect, sync_playwright

        origin = base_url(self.gateway_port)
        self.provider.browser_callback = origin + "/admin/"
        errors: list[str] = []
        paths: list[tuple[str, str]] = []
        with (
            built_panel() as panel,
            self.gateway(ui_url=panel),
            self.api(),
            sync_playwright() as playwright,
            playwright.chromium.launch(headless=True) as chromium,
        ):
            context = chromium.new_context(locale="en-US")
            page = context.new_page()
            page.on("pageerror", lambda exc: errors.append(f"{exc.name}: {exc.message}"))

            def record(request: object) -> None:
                from playwright.sync_api import Request

                assert isinstance(request, Request)
                target = urlsplit(request.url)
                paths.append((target.netloc, target.path))
                if target.scheme in {"http", "https"}:
                    if target.netloc not in {
                        urlsplit(origin).netloc,
                        urlsplit(self.provider.settings.issuer_url).netloc,
                    }:
                        errors.append("unexpected external browser request")
                    if "authorization" in request.headers:
                        errors.append("browser sent provider bearer credential")

            page.on("request", record)
            page.goto(origin + "/admin/#dashboard", wait_until="domcontentloaded")
            expect(page.get_by_role("button", name="Sign in with your account")).to_be_visible(
                timeout=15000
            )
            page.evaluate("""() => {
                localStorage.setItem("briareus:identity:v1", "synthetic-legacy-user");
                localStorage.setItem("briareus:oidc-transactions:v1", "synthetic-legacy-proof");
            }""")
            page.goto(
                origin + "/admin/?identity_error=verificationFailed#dashboard",
                wait_until="domcontentloaded",
            )
            expect(page.get_by_role("alert")).to_contain_text(
                "Gateway could not verify", timeout=15000
            )
            button = page.get_by_role("button", name="Sign in with your account")
            expect(button).to_be_visible(timeout=15000)
            with page.expect_response(
                lambda response: (
                    urlsplit(response.url).path == "/api/bootstrap" and response.status == 200
                ),
                timeout=20000,
            ):
                button.click()
            logout = page.get_by_role("button", name="Выйти", exact=True)
            expect(logout).to_be_visible(timeout=15000)
            self.assertEqual(self.provider.code_exchanges, 1)
            self.assertEqual(self.provider.refresh_exchanges, 1)
            self.assertTrue(
                page.evaluate("""() =>
                localStorage.getItem("briareus:identity:v1") === null &&
                localStorage.getItem("briareus:oidc-transactions:v1") === null &&
                !document.cookie.includes("briareus-local-session")
            """)
            )
            cookies = [c for c in context.cookies(origin) if c["name"] == "briareus-local-session"]
            self.assertEqual(len(cookies), 1)
            self.assertTrue(cookies[0]["httpOnly"])
            self.assertEqual(cookies[0]["sameSite"], "Lax")
            with page.expect_response(
                lambda response: (
                    urlsplit(response.url).path == "/api/bootstrap" and response.status == 200
                ),
                timeout=20000,
            ):
                page.reload(wait_until="domcontentloaded")
            expect(logout).to_be_visible(timeout=15000)
            self.assertEqual(self.provider.code_exchanges, 1)
            with page.expect_response(
                lambda response: (
                    urlsplit(response.url).path == "/api/identity/logout" and response.status == 204
                ),
                timeout=10000,
            ):
                logout.click()
            expect(page.get_by_role("button", name="Войти через учётную запись")).to_be_visible(
                timeout=10000
            )
            self.assertFalse(
                any(c["name"] == "briareus-local-session" for c in context.cookies(origin))
            )
            self.assertIn((urlsplit(self.provider.settings.issuer_url).netloc, "/authorize"), paths)
            self.assertFalse(
                any(
                    path in {"/token", "/.well-known/openid-configuration", "/oauth/v2/keys"}
                    for _, path in paths
                )
            )
            self.assertEqual(errors, [])
            context.close()
