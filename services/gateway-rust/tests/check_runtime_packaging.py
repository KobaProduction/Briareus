"""Native Gateway runtime admission and deployment packaging."""

from __future__ import annotations

import socket
import subprocess
import time
import unittest
from pathlib import Path

import httpx
import yaml

ROOT = Path(__file__).resolve().parents[3]
GATEWAY = ROOT / "services/gateway-rust"
BINARY = ROOT / "services/gateway-rust/target/debug/briareus-gateway-rust"


class GatewayRuntimeContracts(unittest.TestCase):
    def test_only_public_coolify_entrypoint_owns_ingress(self) -> None:
        local = yaml.safe_load((GATEWAY / "docker-compose.yaml").read_text())
        model = yaml.safe_load((GATEWAY / "docker-compose.coolify.yaml").read_text())
        self.assertEqual(set(model["services"]), {"gateway"})
        service = model["services"]["gateway"]
        self.assertEqual(service["command"], ["--public"])
        self.assertEqual(local["services"]["gateway"]["command"], ["--local"])
        self.assertEqual(local["services"]["gateway"]["ports"], ["127.0.0.1:18080:8000"])
        for field in ("ports", "labels", "container_name", "hostname"):
            self.assertNotIn(field, service)
        self.assertEqual(service["networks"], ["default"])
        self.assertEqual(model["networks"], {"default": {}})
        self.assertTrue(service["read_only"])
        self.assertEqual(service["cap_drop"], ["ALL"])
        self.assertNotIn("root", service["user"])
        self.assertNotIn("GATEWAY_PRIVATE_PREVIEW", service["environment"])
        for name in ("OIDC_ISSUER_URL", "OIDC_AUDIENCE", "BRIAREUS_NODE_ID", "VALKEY_PASSWORD"):
            self.assertIn(":?", service["environment"][name])

    def test_docker_context_is_only_native_source(self) -> None:
        recipe = (GATEWAY / "Dockerfile").read_text()
        ignored = (GATEWAY / "Dockerfile.dockerignore").read_text()
        self.assertIn("USER 10001:10001", recipe)
        self.assertIn("cargo build --release --locked", recipe)
        self.assertIn("**/target/**", ignored)
        for line in recipe.splitlines():
            if not line.startswith("COPY ") or "--from=" in line:
                continue
            for source in line.split()[1:-1]:
                self.assertTrue((ROOT / source).exists(), source)
                self.assertNotIn("services/gateway/", source)

    def test_local_container_starts_with_synthetic_authorities_and_no_fixture_routing(self) -> None:
        if not BINARY.is_file():
            raise RuntimeError("Build the Rust Gateway binary before mode acceptance tests")
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        env = {
            "BIND_HOST": "0.0.0.0",
            "PORT": str(port),
            "BRIAREUS_NODE_ID": "test",
            "CONTROL_PANEL_URL": "http://127.0.0.1:1",
            "CONTROL_PANEL_UI_URL": "http://127.0.0.1:1",
            "MCP_PUBLIC_BASE_URL": f"http://127.0.0.1:{port}",
            "OIDC_ISSUER_URL": "http://127.0.0.1:1",
            "OIDC_AUDIENCE": "synthetic-project",
            "BRIAREUS_SERVICE_TOKEN": "synthetic-private-service",
            "OIDC_TOKEN_VERIFICATION": "jwt",
            "OIDC_JWT_ALGORITHMS": "RS256",
            "OIDC_ROLES_CLAIM_PATH": '["roles"]',
            "OIDC_ROLES_FORMAT": "list",
            "VALKEY_PASSWORD": "synthetic-valkey-password",
            "VALKEY_URL": "redis://127.0.0.1:1/0",
            "DEPLOYMENT_ENVIRONMENT": "test",
        }
        env.pop("RUST_GATEWAY_SHADOW_ONLY", None)
        env.pop("GATEWAY_SHADOW_TARGETS_JSON", None)
        with subprocess.Popen(
            [str(BINARY), "--local"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE
        ) as process:
            try:
                with httpx.Client(timeout=0.4, trust_env=False) as client:
                    for _ in range(75):
                        if process.poll() is not None:
                            raise AssertionError("Local Gateway exited before readiness")
                        try:
                            health = client.get(f"http://127.0.0.1:{port}/health")
                            if health.status_code == 200:
                                self.assertEqual(health.json()["node"], "test")
                                break
                        except httpx.HTTPError:
                            pass
                        time.sleep(0.04)
                    else:
                        self.fail("Local Gateway did not become ready")
                    # Authorization cannot be bypassed via a discovered route.
                    unauthorized = client.post(
                        f"http://127.0.0.1:{port}/observability/signoz/mcp",
                        headers={"Accept": "application/json, text/event-stream"},
                        json={"jsonrpc": "2.0", "id": 1, "method": "tools/list"},
                    )
                    self.assertNotEqual(unauthorized.status_code, 200)
            finally:
                process.terminate()
                process.communicate(timeout=5)

    def test_public_gateway_preserves_existing_identity_contract(self) -> None:
        public = yaml.safe_load((GATEWAY / "docker-compose.coolify.yaml").read_text())["services"][
            "gateway"
        ]
        env = public["environment"]
        self.assertEqual(env["SERVICE_URL_GATEWAY_8000"], "/")
        self.assertEqual(env["SERVICE_URL_GATEWAY"], "${SERVICE_URL_GATEWAY}")
        self.assertNotIn("MCP_PUBLIC_BASE_URL", env)
        for key in (
            "OIDC_ISSUER_URL",
            "OIDC_AUDIENCE",
            "BRIAREUS_NODE_ID",
            "BRIAREUS_SERVICE_TOKEN",
            "VALKEY_PASSWORD",
            "DEPLOYMENT_ENVIRONMENT",
        ):
            self.assertEqual(env[key], "${" + key + ":?}")
        self.assertEqual(env["OIDC_INTROSPECTION_CLIENT_ID"], "${OIDC_INTROSPECTION_CLIENT_ID:-}")
        self.assertEqual(
            env["OIDC_INTROSPECTION_CLIENT_SECRET"], "${OIDC_INTROSPECTION_CLIENT_SECRET:-}"
        )
        self.assertEqual(env["CONTROL_PANEL_URL"], "http://control-panel-api:8000")
        self.assertEqual(env["CONTROL_PANEL_UI_URL"], "http://control-panel-ui:8080")
        self.assertEqual(env["VALKEY_URL"], "redis://valkey:6379/0")
        for name in (
            "OIDC_CLIENT_ID",
            "OIDC_CLIENT_SECRET",
            "OIDC_BROWSER_CLIENT_ID",
            "OIDC_PANEL_CLIENT_ID",
            "OIDC_PROVISIONING_TOKEN",
            "MACHINE_OAUTH_CLIENT_ID",
            "MACHINE_OAUTH_CLIENT_SECRET",
        ):
            self.assertNotIn(name, env)

    def test_local_container_rejects_shadow_target_override(self) -> None:
        if not BINARY.is_file():
            raise RuntimeError("Build the Rust Gateway binary before mode acceptance tests")
        env = {
            "BIND_HOST": "0.0.0.0",
            "VALKEY_PASSWORD": "synthetic-valkey-password",
            "OIDC_ISSUER_URL": "http://127.0.0.1:1",
            "GATEWAY_SHADOW_TARGETS_JSON": "{}",
        }
        result = subprocess.run(
            [str(BINARY), "--local"], env=env, capture_output=True, timeout=5, check=False
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"forbids shadow fixture target overrides", result.stderr)

    def test_process_rejects_unsafe_modes_before_network_access(self) -> None:
        if not BINARY.is_file():
            raise RuntimeError("Build the Rust Gateway binary before mode acceptance tests")
        base = {
            "BIND_HOST": "127.0.0.1",
            "BRIAREUS_NODE_ID": "test",
            "CONTROL_PANEL_URL": "http://127.0.0.1:1",
            "CONTROL_PANEL_UI_URL": "http://127.0.0.1:1",
        }
        cases = (
            (["--local"], {}),
            ([], {"RUST_GATEWAY_SHADOW_ONLY": "true", "BIND_HOST": "0.0.0.0"}),
            (["--local"], {"BIND_HOST": "0.0.0.0"}),
            (["--local"], {"RUST_GATEWAY_SHADOW_ONLY": "true"}),
            (["--public"], {"RUST_GATEWAY_SHADOW_ONLY": "true"}),
        )
        for arguments, variables in cases:
            with self.subTest(arguments=arguments, variables=variables):
                env = {**base, **variables}
                result = subprocess.run(
                    [str(BINARY), *arguments], env=env, capture_output=True, timeout=5, check=False
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(b"Rust Gateway requires", result.stderr)


if __name__ == "__main__":
    unittest.main()
