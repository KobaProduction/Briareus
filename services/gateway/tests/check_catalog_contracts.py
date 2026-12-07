"""Source ownership: native Gateway catalog and exact Watch Paths."""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "shared/services/catalog/src"))
from briareus_service_catalog import BUILTIN_SERVICES  # noqa: E402

from scripts.briareus_catalog import dependency_paths  # noqa: E402
from scripts.deployment_layout import discover_services  # noqa: E402


class GatewayCatalogContract(unittest.TestCase):
    def test_shared_catalog_identity_is_canonical(self) -> None:
        source = ROOT / "shared/services/catalog/src/briareus_service_catalog/catalog.json"
        actual = json.loads(source.read_text())
        self.assertFalse((ROOT / "services/gateway/catalog.json").exists())
        expected = [service.model_dump() for service in BUILTIN_SERVICES]
        self.assertEqual(actual, expected)
        self.assertEqual(len(actual), len({service["id"] for service in actual}))

    def test_analyzer_identities_and_paths_are_explicit(self) -> None:
        services = {service.id: service for service in BUILTIN_SERVICES}
        self.assertNotIn("analysis", services)
        self.assertEqual(services["analysis-g"].name, "Analyzer-G")
        self.assertEqual(services["analysis-r"].name, "Analyzer-R")
        self.assertEqual(services["analysis-g"].mcp_path, "/analysis/analysis-g/mcp")
        self.assertEqual(services["analysis-r"].mcp_path, "/analysis/analysis-r/mcp")

    def test_server_uses_infrastructure_namespace_without_renaming_identity(self) -> None:
        services = {service.id: service for service in BUILTIN_SERVICES}
        server = services["server"]
        self.assertEqual(server.group, "infrastructure")
        self.assertEqual(server.mcp_path, "/infrastructure/server/mcp")
        self.assertEqual(server.internal_origin, "http://server-mcp-hand:8000")
        self.assertEqual(services["serena"].mcp_path, "/server/serena/mcp")

    def test_only_the_native_gateway_is_deployable(self) -> None:
        gateways = [owner for owner in discover_services(ROOT) if "gateway" in owner.name]
        self.assertEqual(len(gateways), 1)
        gateway = gateways[0]
        self.assertEqual(gateway.name, "gateway")
        self.assertEqual(gateway.runtime, "native")
        self.assertEqual(gateway.directory, ROOT / "services/gateway")
        self.assertEqual(gateway.source_owners, ())
        self.assertEqual(gateway.watch_paths(ROOT), ("services/gateway/**",))
        self.assertEqual(
            set(dependency_paths(gateway)),
            {
                "services/gateway/**",
                "shared/oidc-verifier/**",
                "shared/contracts/skills/**",
                "shared/service-discovery/**",
                "shared/services/catalog/**",
                "shared/telemetry/**",
            },
        )
        self.assertTrue((ROOT / "services/gateway/docker-compose.yaml").is_file())
        self.assertFalse((ROOT / "services/gateway/docker-compose.preview.yaml").exists())


if __name__ == "__main__":
    unittest.main()
