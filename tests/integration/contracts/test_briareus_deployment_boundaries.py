from __future__ import annotations

import fnmatch
import shutil
import subprocess
import tempfile
import unittest
from dataclasses import dataclass
from pathlib import Path
from unittest.mock import patch

from bootstrap_zitadel import (
    ApiItem,
    ApiReply,
    BootstrapState,
    LocalIdentityApi,
    provision_client,
    provision_project,
    provision_roles,
)
from briareus_catalog import (
    dependency_paths,
    export_text,
    refresh,
    source_closure,
)
from briareus_local import (
    LocalService,
    bootstrap_identity,
    compose,
    compose_command,
    ensure_deployment_environment,
    prepare_local_server_home,
    preserve_local_configuration,
    require_legacy_stack_stopped,
    require_replaced_writers_stopped,
    runtime_values,
    start_units,
)
from ci_plan import plan
from deployment_layout import discover_services
from deployment_models import Mount, service_mounts
from deployment_models import generic_model as load_model

from scripts.compose_yaml import mapping

ROOT = next(
    parent for parent in Path(__file__).resolve().parents if (parent / "AGENTS.md").is_file()
)


@dataclass(frozen=True)
class Deployment:
    name: str
    compose: str
    watchers: tuple[str, ...]


class LocalIdentityBootstrapContracts(unittest.TestCase):
    def test_local_gateway_reuses_registered_public_client_without_writes(self) -> None:
        api = LocalIdentityApi("http://auth.briareus.localhost:18081", "fixture-only-token")
        existing = BootstrapState(project_id="project", app_id="old-app", client_id="old-public")
        with patch.object(api, "request", return_value=ApiReply(public_client=True)) as request:
            self.assertEqual(
                provision_client(api, existing, Path("."), "http://localhost:18080"), existing
            )
            request.assert_called_once_with(
                "/management/v1/projects/project/apps/old-app", None, method="GET"
            )

    def test_identity_provider_returns_unassigned_users_to_application_access_check(self) -> None:
        api = LocalIdentityApi("http://auth.briareus.localhost:18081", "fixture-only-token")
        with patch.object(api, "request", return_value=ApiReply()) as request:
            self.assertEqual(
                provision_project(api, BootstrapState(project_id="project")), "project"
            )
        request.assert_called_once_with(
            "/management/v1/projects/project",
            {"name": "Briareus Local", "projectRoleAssertion": True, "projectRoleCheck": False},
            method="PUT",
        )

    def test_unchanged_fixture_access_grant_is_not_updated(self) -> None:
        api = LocalIdentityApi("http://auth.briareus.localhost:18081", "fixture-only-token")
        with patch.object(
            api,
            "request",
            side_effect=[
                ApiReply(items=(ApiItem("", "localhost"),)),
                ApiReply(items=(ApiItem("grant", "", ("localhost",)),)),
            ],
        ) as request:
            provision_roles(api, BootstrapState(project_id="project", subject="human"))
        self.assertEqual(request.call_count, 2)
        self.assertEqual(request.call_args.args[0], "/management/v1/users/grants/_search")


def deployments() -> tuple[Deployment, ...]:
    return tuple(
        Deployment(owner.name, owner.compose.relative_to(ROOT).as_posix(), owner.watch_paths(ROOT))
        for owner in discover_services(ROOT)
    )


def consumers(changed_path: str) -> frozenset[str]:
    """Build/CI dependency consumers, not automatic Coolify redeploys."""
    return frozenset(
        owner.name
        for owner in discover_services(ROOT)
        if any(fnmatch.fnmatchcase(changed_path, pattern) for pattern in dependency_paths(owner))
    )


class DeploymentIsolationContracts(unittest.TestCase):
    def setUp(self) -> None:
        configuration = patch("briareus_local.local_configuration", return_value={})
        configuration.start()
        self.addCleanup(configuration.stop)

    def test_local_overrides_preserve_credentials_volume_names_and_writer_guard(self) -> None:
        configuration = {
            "volume_overrides": {"BRIAREUS_LOCAL_POSTGRES_VOLUME": "existing-postgres-data"},
            "previous_projects": ["previous-application-owner"],
        }
        with tempfile.TemporaryDirectory() as directory:
            runtime = Path(directory) / "runtime.env"
            runtime.write_text(
                "BRIAREUS_GHIDRA_ENGINE_TOKEN=retain-exact-secret\nPOSTGRES_PASSWORD=keep\n"
            )
            with patch("briareus_local.local_configuration", return_value=configuration):
                preserve_local_configuration(runtime)
                first = runtime.read_bytes()
                preserve_local_configuration(runtime)
                self.assertEqual(first, runtime.read_bytes())
                values = runtime_values(runtime)
                self.assertEqual(values["BRIAREUS_GHIDRA_ENGINE_TOKEN"], "retain-exact-secret")
                self.assertEqual(values["BRIAREUS_LOCAL_POSTGRES_VOLUME"], "existing-postgres-data")
                self.assertEqual(values["POSTGRES_PASSWORD"], "keep")
                with patch(
                    "briareus_local.subprocess.check_output", return_value="writer-id"
                ) as inspect:
                    with self.assertRaisesRegex(ValueError, "previous-application-owner"):
                        require_legacy_stack_stopped()
                    self.assertIn(
                        "label=com.docker.compose.project=previous-application-owner",
                        inspect.call_args.args[0],
                    )

    def test_retired_local_alias_configuration_is_rejected_without_writes(self) -> None:
        configuration = {
            "environment_aliases": {"PREVIOUS_ENGINE_TOKEN": "BRIAREUS_GHIDRA_ENGINE_TOKEN"},
        }
        with tempfile.TemporaryDirectory() as directory:
            runtime = Path(directory) / "runtime.env"
            runtime.write_text("PREVIOUS_ENGINE_TOKEN=retain-exact-secret\n")
            before = runtime.read_bytes()
            with (
                patch("briareus_local.local_configuration", return_value=configuration),
                self.assertRaisesRegex(ValueError, "environment_aliases"),
            ):
                preserve_local_configuration(runtime)
            self.assertEqual(runtime.read_bytes(), before)

    def test_renamed_dependency_checks_only_the_previous_service_writer(self) -> None:
        configuration = {
            "replaced_services": {
                "dependencies": [{"project": "existing-dependencies", "service": "previous-mcp"}]
            }
        }
        with (
            patch("briareus_local.local_configuration", return_value=configuration),
            patch("briareus_local.subprocess.check_output", return_value="old-writer") as inspect,
        ):
            require_replaced_writers_stopped(["control-panel-api"])
            inspect.assert_not_called()
            with self.assertRaisesRegex(ValueError, "Stop the previous previous-mcp container"):
                require_replaced_writers_stopped(["dependencies"])
            self.assertIn(
                "label=com.docker.compose.project=existing-dependencies", inspect.call_args.args[0]
            )
            self.assertIn(
                "label=com.docker.compose.service=previous-mcp", inspect.call_args.args[0]
            )

    def test_api_start_does_not_require_old_data_transfer_receipts(self) -> None:
        api = LocalService(
            "control-panel-api", ROOT / "services/control-panel/api/docker-compose.yaml"
        )
        with (
            tempfile.TemporaryDirectory() as directory,
            patch("briareus_local.STATE", Path(directory)),
            patch("briareus_local.require_legacy_stack_stopped"),
            patch("briareus_local.networks"),
            patch("briareus_local.selected", return_value=(api,)),
            patch("briareus_local.subprocess.run", return_value=subprocess.CompletedProcess([], 0)),
            patch("briareus_local.compose") as compose,
        ):
            start_units(["control-panel-api"])
        self.assertEqual(compose.call_count, 1)
        self.assertEqual(compose.call_args.args[0], api)

    def test_required_environment_selects_generic_networks_and_preserves_volume_authority(
        self,
    ) -> None:
        for unit in deployments():
            with self.subTest(unit=unit.name):
                model = load_model(ROOT / unit.compose)
                for value in mapping(model["services"]).values():
                    environment = mapping(mapping(value)["environment"])
                    self.assertEqual(
                        environment["DEPLOYMENT_ENVIRONMENT"], "${DEPLOYMENT_ENVIRONMENT:?}"
                    )
                    self.assertNotIn("OTEL_ENVIRONMENT", environment)
                    if "OTEL_SERVICE_NAME" in environment:
                        self.assertEqual(environment["OTEL_ENDPOINT"], "${OTEL_ENDPOINT:-}")
                        self.assertEqual(environment["OTEL_BEARER_TOKEN"], "${OTEL_BEARER_TOKEN:-}")
                        self.assertEqual(
                            environment["OTEL_NAMESPACE"], "${OTEL_NAMESPACE:-briareus}"
                        )
                for value in mapping(model.get("networks", {})).values():
                    self.assertIn("${DEPLOYMENT_ENVIRONMENT:?}", str(mapping(value)["name"]))
                for key, value in mapping(model.get("volumes", {})).items():
                    volume = mapping(value)
                    if Path(unit.compose).parent.name == "ghidra" and key in {
                        "ghidra-projects",
                        "ghidra-control",
                    }:
                        self.assertIs(volume.get("external"), True)
                        self.assertEqual(
                            volume["name"],
                            "${GHIDRA_PROJECTS_VOLUME}"
                            if key == "ghidra-projects"
                            else "${GHIDRA_DATA_VOLUME}",
                        )
                    elif unit.name == "serena" and key == "serena-state":
                        self.assertIs(volume.get("external"), True)
                        self.assertEqual(volume["name"], "${SERENA_STATE_VOLUME:?}")
                        engine = load_model(ROOT / "engines/serena/docker-compose.yaml")
                        self.assertEqual(mapping(engine["volumes"])[key], volume)
                    else:
                        self.assertIn("${DEPLOYMENT_ENVIRONMENT:?}", str(volume["name"]))

    def test_dependencies_share_one_resource_and_identity_stays_an_external_fixture(self) -> None:
        model = load_model(ROOT / "services/dependencies/docker-compose.yaml")
        self.assertEqual(
            set(mapping(model["services"])),
            {"postgres", "valkey", "chromium"},
        )
        adapter = load_model(ROOT / "services/hands/analysis-g/docker-compose.yaml")
        environment = mapping(
            mapping(mapping(adapter["services"])["analysis-g-mcp-hand"])["environment"]
        )
        self.assertEqual(environment["GHIDRA_MCP_URL"], "http://ghidra-mcp-hand:8000/mcp")
        analysis = load_model(ROOT / "services/hands/ghidra/docker-compose.yaml")
        service = mapping(mapping(analysis["services"])["ghidra-mcp-hand"])
        self.assertNotIn("volumes", mapping(mapping(adapter["services"])["analysis-g-mcp-hand"]))
        self.assertNotIn("GHIDRA_MCP_WORKER_URLS", environment)
        self.assertNotIn("GHIDRA_MCP_AUTH_TOKEN", environment)
        self.assertNotIn("GHIDRA_WORKER_CONTROL_DIR", environment)
        native = mapping(service["environment"])
        self.assertEqual(native["GHIDRA_MCP_WORKER_URLS"], "${GHIDRA_MCP_WORKER_URLS:?}")
        self.assertEqual(native["GHIDRA_MCP_AUTH_TOKEN"], "${GHIDRA_MCP_AUTH_TOKEN:?}")
        self.assertEqual(
            native["GHIDRA_MCP_EXCLUSIVE_WORKERS"], "${GHIDRA_MCP_EXCLUSIVE_WORKERS:?}"
        )
        for key in ("GHIDRA_PROJECTS_VOLUME", "GHIDRA_DATA_VOLUME"):
            self.assertEqual(native[key], "${" + key + ":?}")
        self.assertNotIn("GHIDRA_DIRECT_UPLOAD_URL", native)
        self.assertNotIn("GHIDRA_URL", native)
        mounts = {mapping(item)["source"]: mapping(item) for item in service["volumes"]}
        self.assertIs(mounts["ghidra-projects"]["read_only"], True)
        self.assertEqual(mounts["ghidra-projects"]["target"], "/projects")
        self.assertEqual(mapping(mounts["ghidra-control"]["volume"])["subpath"], "bridge")
        self.assertEqual(mounts["ghidra-control"]["target"], "/run/ghidra-control")
        owner = ROOT / "services/hands/ghidra"
        self.assertTrue((owner / "Cargo.toml").is_file())
        self.assertFalse((owner / "pyproject.toml").exists())
        self.assertFalse((owner / "src/briareus_ghidra").exists())
        recipe = (owner / "Dockerfile").read_text()
        self.assertIn("FROM rust:", recipe)
        self.assertNotIn("python", recipe.lower())
        self.assertEqual(set(mapping(model["networks"])), {"briareus-private"})
        all_services = {
            name
            for unit in deployments()
            for name in mapping(load_model(ROOT / unit.compose)["services"])
        }
        self.assertEqual(len(all_services), len(deployments()) + 2)
        self.assertTrue(
            {
                "playwright-mcp-hand",
                "signoz-mcp-hand",
                "coolify-mcp-hand",
                "github-mcp-hand",
                "gitlab-mcp-hand",
            }.issubset(all_services)
        )
        self.assertNotIn("web", all_services)
        self.assertNotIn("observability", all_services)
        self.assertNotIn("chrome-devtools", all_services)
        self.assertNotIn("external-playwright", all_services)
        self.assertIn("server-mcp-hand", all_services)
        self.assertNotIn("files", all_services)
        self.assertNotIn("terminal", all_services)
        server = next(unit for unit in discover_services(ROOT) if unit.name == "server")
        self.assertEqual(server.runtime, "native")
        self.assertEqual(server.source_owners, ())
        self.assertTrue((server.directory / "Cargo.toml").is_file())
        self.assertTrue((server.directory / "Cargo.lock").is_file())
        recipe = (server.directory / "Dockerfile").read_text()
        self.assertIn("FROM rust:", recipe)
        self.assertIn('CMD ["/usr/local/bin/briareus-server"]', recipe)
        self.assertNotIn("briareus_service_runtime.asgi", recipe)
        self.assertIn("system-packages.txt", recipe)
        self.assertIn("uv:python3.13", recipe)
        self.assertFalse((server.directory / "pyproject.toml").exists())
        self.assertFalse((server.directory / "uv.lock").exists())
        self.assertFalse((server.directory / "src/briareus_server").exists())
        for shared in (
            "cache",
            "hand-core",
            "mcp-runtime",
            "service-discovery",
            "services/catalog",
            "telemetry",
        ):
            self.assertIn(f"shared/{shared}/**", dependency_paths(server))
        from briareus_mcp_resources import MCP_SURFACE_PATHS

        self.assertEqual(MCP_SURFACE_PATHS["server"], "/infrastructure/server/mcp")
        self.assertNotIn("files", MCP_SURFACE_PATHS)
        self.assertNotIn("terminal", MCP_SURFACE_PATHS)
        self.assertNotIn("auth", all_services)
        self.assertFalse(any(name.startswith("zitadel") for name in all_services))
        fixture = load_model(ROOT / "tests/fixtures/zitadel/docker-compose.yaml")
        self.assertEqual(set(mapping(fixture["networks"])), {"identity-private"})
        identity_network = mapping(mapping(fixture["networks"])["identity-private"])
        self.assertFalse(identity_network.get("internal", False))
        ingress = mapping(mapping(fixture["services"])["zitadel-ingress"])
        self.assertEqual(ingress["ports"], ["127.0.0.1:18081:18081"])
        self.assertEqual(ingress["networks"], ["identity-private"])

    def test_dependencies_have_only_their_own_external_infrastructure_inputs(self) -> None:
        owners = discover_services(ROOT)
        dependency = next(unit for unit in owners if unit.name == "dependencies")
        self.assertEqual(dependency.source_owners, ())
        self.assertIsNone(dependency.dockerfile)
        self.assertEqual(dependency.watch_paths(ROOT), ("services/dependencies/**",))
        self.assertEqual(dependency_paths(dependency), dependency.watch_paths(ROOT))
        for owner in owners:
            if owner.name != "dependencies":
                self.assertNotIn("services/dependencies/**", owner.watch_paths(ROOT))
        for path in (
            "shared/contracts/json-values/src/briareus_json_values/__init__.py",
            "shared/python/environment-models/src/briareus_environment_models/__init__.py",
            "shared/server/workspace-mount/src/briareus_server_mount/__init__.py",
            "services/hands/web/playwright/src/control.rs",
        ):
            self.assertNotIn("dependencies", consumers(path))
        dependency_dir = ROOT / "services/dependencies"
        services = mapping(load_model(dependency_dir / "docker-compose.yaml")["services"])
        for name, value in services.items():
            build = mapping(value).get("build")
            if build is None:
                continue
            build = mapping(build)
            context = (dependency_dir / str(build["context"])).resolve()
            self.assertTrue(context.is_relative_to(dependency_dir))
            recipe = (context / str(build["dockerfile"])).read_text()
            with self.subTest(image=name):
                self.assertNotIn("/app/src", recipe)
                self.assertNotIn("COPY shared/", recipe)
                self.assertNotIn("COPY services/", recipe)
                for line in recipe.splitlines():
                    if line.startswith("COPY ") and "--from=" not in line:
                        for source in line.split()[1:-1]:
                            self.assertFalse(source.startswith(("/", "../")), source)
                            self.assertTrue((context / source).is_file(), source)

    def test_narrow_policy_modules_select_only_their_semantic_consumers(self) -> None:
        expected = {capability: set() for capability in ("github", "gitlab", "terminal", "browser")}
        for capability, owners in expected.items():
            path = f"shared/policies/{capability}/src/briareus_{capability}_policy/__init__.py"
            with self.subTest(capability=capability):
                self.assertEqual(consumers(path), owners)
                selected = plan([path])
                self.assertEqual(set(selected["areas"]), owners or {"non-code"})
                self.assertNotIn("dependencies", selected["areas"])
        for unit in deployments():
            self.assertNotIn("shared/contracts/**", unit.watchers)
            self.assertNotIn("shared/policies/**", unit.watchers)
            self.assertNotIn("shared/python/**", unit.watchers)

    def test_native_source_control_dependency_ownership(self) -> None:
        owners = {owner.name: owner for owner in discover_services(ROOT)}
        for provider in ("github", "gitlab"):
            with self.subTest(provider=provider):
                owner = owners[provider]
                self.assertEqual(owner.runtime, "native")
                self.assertEqual(owner.watch_paths(ROOT), (f"services/hands/svc/{provider}/**",))
                other = "gitlab" if provider == "github" else "github"
                self.assertNotIn(f"services/hands/svc/{other}/**", dependency_paths(owner))
        self.assertEqual(consumers("shared/git/src/policy.rs"), {"github", "gitlab"})

    def test_server_browser_git_and_api_mount_the_same_canonical_workspace(self) -> None:
        expected = {
            "server",
            "playwright",
            "github",
            "gitlab",
            "control-panel-api",
            "ghidra",
            "serena",
        }
        watched = consumers("shared/server/workspace-mount/src/briareus_server_mount/__init__.py")
        # Native owners retain the mount contract without importing the Python package.
        self.assertEqual(watched, set())
        self.assertEqual(consumers("shared/git/src/local_git.rs"), {"github", "gitlab"})
        volumes = set()
        for unit in deployments():
            if unit.name not in expected:
                continue
            model = load_model(ROOT / unit.compose)
            service_name = (
                unit.name + "-mcp-hand" if unit.compose.startswith("services/hands/") else unit.name
            )
            service = mapping(mapping(model["services"])[service_name])
            environment = mapping(service["environment"])
            with self.subTest(owner=unit.name):
                self.assertEqual(
                    environment["SERVER_MOUNT_PATH"], "${SERVER_MOUNT_PATH:-/workspace}"
                )
                self.assertNotIn("FILE_WORKSPACE_ROOT", environment)
                self.assertNotIn("TERMINAL_WORKSPACE_ROOT", environment)
                self.assertIn(
                    Mount(
                        "workspace",
                        "${SERVER_MOUNT_PATH:-/workspace}",
                        read_only=unit.name == "serena",
                    ),
                    service_mounts(service),
                )
                if unit.name == "serena":
                    engine = load_model(ROOT / "engines/serena/docker-compose.yaml")
                    worker = mapping(mapping(engine["services"])["serena-engine"])
                    self.assertIn(
                        Mount("workspace", "${SERVER_MOUNT_PATH:-/workspace}"),
                        service_mounts(worker),
                    )
                    self.assertEqual(
                        mapping(engine["volumes"])["workspace"],
                        mapping(model["volumes"])["workspace"] | {"external": True},
                    )
                volumes.add(mapping(mapping(model["volumes"])["workspace"])["name"])
        self.assertEqual(volumes, {"briareus-v1-${DEPLOYMENT_ENVIRONMENT:?}-workspace"})

    def test_local_home_preflight_uses_the_configured_volume_and_legacy_guard(self) -> None:
        service = LocalService("server", ROOT / "services/hands/server/docker-compose.yaml")
        values = {
            "BRIAREUS_LOCAL_WORKSPACE_VOLUME": "existing-workspace",
            "BRIAREUS_LOCAL_TERMINAL_HOME_VOLUME": "existing-home",
        }
        with (
            patch("briareus_local.runtime_values", return_value=values),
            patch.dict("os.environ", {}, clear=True),
            patch(
                "briareus_local.subprocess.check_output",
                return_value="existing-workspace\nexisting-home\n",
            ),
            patch("briareus_local.subprocess.run", return_value=subprocess.CompletedProcess([], 0)),
            patch("briareus_local.run") as run,
        ):
            prepare_local_server_home(service)
        command = run.call_args.args[0]
        self.assertIn(
            "type=volume,source=existing-workspace,target=/workspace,volume-nocopy", command
        )
        self.assertIn("--network", command)
        self.assertEqual(command[-1], "legacy")
        self.assertIn("Migrate the existing terminal-home volume", command[-3])
        self.assertIn("Migrate the existing home/agent subpath", command[-3])
        self.assertIn("/workspace/caches/server/data", command[-3])

    def test_server_home_is_a_subpath_of_the_single_workspace_volume(self) -> None:
        owner = ROOT / "services/hands/server"
        for name in ("docker-compose.yaml", "docker-compose.coolify.yaml"):
            with self.subTest(entrypoint=name):
                model = load_model(owner / name)
                self.assertEqual(set(mapping(model["volumes"])), {"workspace"})
                service = mapping(mapping(model["services"])["server-mcp-hand"])
                mounts = service["volumes"]
                assert isinstance(mounts, list)
                home = [mapping(m) for m in mounts if mapping(m)["target"] == "/home/agent"]
                self.assertEqual(len(home), 1)
                self.assertEqual(home[0]["source"], "workspace")
                self.assertEqual(home[0]["volume"], {"subpath": ".state/server", "nocopy": True})
                caches = [
                    mapping(m) for m in mounts if mapping(m)["target"] == "/var/cache/briareus"
                ]
                self.assertEqual(len(caches), 1)
                self.assertEqual(caches[0]["source"], "workspace")
                self.assertEqual(
                    caches[0]["volume"], {"subpath": "caches/server/data", "nocopy": True}
                )
                self.assertEqual(
                    mapping(service["environment"])["TERMINAL_CACHE_ROOT"],
                    "${SERVER_MOUNT_PATH:-/workspace}/caches/server/data",
                )
        self.assertNotIn("terminal-home", (owner / "docker-compose.local.yaml").read_text())

    def test_local_projects_have_distinct_lifecycles_and_refuse_live_legacy_writers(self) -> None:
        api = LocalService(
            "control-panel-api", ROOT / "services/control-panel/api/docker-compose.yaml"
        )
        dependency = LocalService(
            "dependencies", ROOT / "services/dependencies/docker-compose.yaml"
        )
        with patch("briareus_local.deployment_environment", return_value="development"):
            self.assertIn("briareus-v1-development-control-panel-api", compose_command(api))
            self.assertIn("briareus-v1-development-dependencies", compose_command(dependency))
        with (
            patch("briareus_local.deployment_environment", return_value="production"),
            self.assertRaisesRegex(ValueError, "preserves development volumes"),
        ):
            compose_command(dependency)
        with (
            patch("briareus_local.subprocess.check_output", return_value="old-active-id\n"),
            self.assertRaisesRegex(ValueError, "Stop the old briareus-v1-local stack"),
        ):
            require_legacy_stack_stopped()
        with patch("briareus_local.subprocess.check_output", return_value=""):
            require_legacy_stack_stopped()

    @unittest.skipUnless(
        shutil.which("docker"), "Host Docker Compose validates generated entrypoints"
    )
    def test_coolify_inputs_stay_synchronized_without_claiming_destination_ownership(self) -> None:
        for unit in deployments():
            generic_path = ROOT / unit.compose
            coolify_path = generic_path.with_name("docker-compose.coolify.yaml")
            with self.subTest(unit=unit.name):
                model = load_model(coolify_path)
                self.assertNotIn("briareus-private", mapping(model["networks"]))
                generic = load_model(generic_path)
                volumes = mapping(model.get("volumes", {}))
                original_volumes = mapping(generic.get("volumes", {}))
                self.assertEqual(set(volumes), set(original_volumes))
                for name, value in original_volumes.items():
                    expected = dict(mapping(value))
                    expected["name"] = str(expected["name"]).replace(
                        "${DEPLOYMENT_ENVIRONMENT:?}", "${DEPLOYMENT_ENVIRONMENT}"
                    )
                    if name in {"workspace", "browser-profile", "browser-transfers"}:
                        expected["external"] = True
                    self.assertEqual(mapping(volumes[name]), expected)
                for name, value in mapping(model["services"]).items():
                    service = mapping(value)
                    self.assertNotIn("ports", service)
                    original = mapping(mapping(generic["services"])[name])
                    for key in ("healthcheck", "restart"):
                        self.assertEqual(service.get(key), original.get(key))
                    environment = mapping(service["environment"])
                    for key, original_value in mapping(original["environment"]).items():
                        if key.endswith("_FILE") or key in {
                            "SERVER_MOUNT_PATH",
                            "BROWSER_DOWNLOADS_PATH",
                        }:
                            continue
                        if name == "gateway" and key == "SERVICE_URL_GATEWAY":
                            self.assertEqual(original_value, "${SERVICE_URL_GATEWAY:?}")
                            self.assertEqual(environment[key], "${SERVICE_URL_GATEWAY}")
                            continue
                        self.assertEqual(environment[key], original_value)

    def test_local_canonical_defaults_preserve_explicit_values_and_are_repeatable(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "runtime.env"
            path.write_text(
                "# retained\nBRIAREUS_SERVICE_TOKEN=fixture=exact\n"
                "OTEL_ENDPOINT=https://collector.example.test\nOTEL_BEARER_TOKEN=keep=exact\n"
            )
            ensure_deployment_environment(path)
            first = path.read_bytes()
            ensure_deployment_environment(path)
            self.assertEqual(path.read_bytes(), first)
            values = runtime_values(path)
            self.assertEqual(values["BRIAREUS_SERVICE_TOKEN"], "fixture=exact")
            self.assertEqual(values["OTEL_BEARER_TOKEN"], "keep=exact")
            self.assertEqual(values["OTEL_ENDPOINT"], "https://collector.example.test")
            self.assertEqual(values["DEPLOYMENT_ENVIRONMENT"], "development")
            self.assertEqual(values["OTEL_NAMESPACE"], "briareus")
            self.assertTrue(path.read_text().startswith("# retained\n"))
            path.write_text("DEPLOYMENT_ENVIRONMENT=development\nOTEL_NAMESPACE=explicit-name\n")
            first = path.read_bytes()
            ensure_deployment_environment(path)
            self.assertEqual(path.read_bytes(), first)

    def test_retired_local_environment_is_rejected_without_secret_rewriting(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "runtime.env"
            for key in (
                "CONTROL_PANEL_SERVICE_TOKEN",
                "CONTROL_PANEL_SESSION_SECRET",
                "OTLP_ENDPOINT",
                "OTLP_BEARER_TOKEN",
                "OTEL_ENVIRONMENT",
                "MCP_PUBLIC_BASE_URL",
                "OIDC_ROLES_FORMAT",
                "ZITADEL_ISSUER_URL",
            ):
                with self.subTest(key=key):
                    path.write_text(f"{key}=fixture\nBRIAREUS_SERVICE_TOKEN=unchanged\n")
                    before = path.read_bytes()
                    with self.assertRaisesRegex(ValueError, key):
                        ensure_deployment_environment(path)
                    self.assertEqual(path.read_bytes(), before)

    def test_invalid_canonical_deployment_environment_is_not_rewritten(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "runtime.env"
            path.write_text("DEPLOYMENT_ENVIRONMENT=local\n")
            before = path.read_bytes()
            with self.assertRaisesRegex(ValueError, "Invalid DEPLOYMENT_ENVIRONMENT"):
                ensure_deployment_environment(path)
            self.assertEqual(path.read_bytes(), before)

    def test_retired_inputs_block_new_compose_work_but_not_stopping(self) -> None:
        api = LocalService(
            "control-panel-api", ROOT / "services/control-panel/api/docker-compose.yaml"
        )
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "runtime.env").write_text(
                "DEPLOYMENT_ENVIRONMENT=development\nCONTROL_PANEL_SERVICE_TOKEN=fixture\n"
            )
            with (
                patch("briareus_local.STATE", root),
                patch.dict("os.environ", {"DEPLOYMENT_ENVIRONMENT": "development"}),
                patch("briareus_local.run") as run,
            ):
                for command in (["build"], ["up", "-d"], ["config", "--quiet"]):
                    with self.assertRaisesRegex(ValueError, "CONTROL_PANEL_SERVICE_TOKEN"):
                        compose(api, command)
                run.assert_not_called()
                compose(api, ["stop"])
                self.assertEqual(run.call_args.args[0][-1], "stop")

    def test_identity_bootstrap_requires_canonical_issuer_in_existing_state(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            identity = root / "identity.env"
            with patch("briareus_local.STATE", root), patch("briareus_local.run") as run:
                identity.write_text("ZITADEL_ISSUER_URL=http://auth.example.localhost\n")
                with self.assertRaisesRegex(ValueError, "ZITADEL_ISSUER_URL"):
                    bootstrap_identity([])
                run.assert_not_called()
                identity.write_text("OIDC_ISSUER_URL=http://auth.example.localhost\n")
                bootstrap_identity([])
                self.assertEqual(
                    run.call_args.args[0][-2:], ["--issuer", "http://auth.example.localhost"]
                )

    def test_ui_and_application_changes_do_not_redeploy_stable_dependencies(self) -> None:
        self.assertEqual(
            consumers("services/control-panel/ui/src/app/App.vue"), {"control-panel-ui"}
        )
        self.assertEqual(
            consumers("services/hands/web/playwright/src/main.rs"),
            {"playwright"},
        )
        self.assertEqual(
            consumers("services/dependencies/chromium/chromium-launch.sh"),
            {"dependencies"},
        )
        self.assertNotIn(
            "dependencies",
            consumers("services/hands/web/playwright/src/main.rs"),
        )
        self.assertEqual(
            consumers("services/control-panel/api/src/identity.rs"),
            {"control-panel-api"},
        )

    def test_owner_globs_select_new_files_without_redeploying_unrelated_resources(self) -> None:
        examples = {
            "services/control-panel/ui/src/features/new-view.vue": {"control-panel-ui"},
            "services/control-panel/api/src/new_feature/handler.rs": {
                "control-panel-api"
            },
            "services/control-panel/api/src/new_policy.rs": {"control-panel-api"},
            "services/hands/web/playwright/src/new_browser_action.rs": {"playwright"},
            "services/hands/svc/github/src/provider/new_provider_action.rs": {"github"},
            "services/hands/svc/gitlab/src/provider/new_provider_action.rs": {"gitlab"},
            "services/hands/observability/signoz/src/new_telemetry_action.rs": {"signoz"},
            "services/hands/observability/grafana/src/new_telemetry_action.rs": {"grafana"},
            "services/hands/server/src/files/new_tools.rs": {"server"},
            "services/hands/server/src/terminal/new_tools.rs": {"server"},
            "services/dependencies/chromium/new-infrastructure.conf": {"dependencies"},
            "services/hands/infrastructure/coolify/src/new_client_feature.rs": {"coolify"},
            "services/control-panel/api/README.md": {"control-panel-api"},
        }
        for path, expected in examples.items():
            with self.subTest(path=path):
                self.assertEqual(consumers(path), expected)

    def test_common_mcp_template_selects_mcp_processes_without_restarting_dependencies(
        self,
    ) -> None:
        from briareus_mcp_resources import MCP_SURFACE_PATHS

        # Native Hands own their Compose and Rust image; they do not depend
        # on the common Python MCP process template.
        self.assertEqual(
            consumers("deploy/templates/mcp-service.yaml"),
            set(MCP_SURFACE_PATHS) - {"signoz", "grafana", "coolify", "serena", "playwright"},
        )
        self.assertNotIn("dependencies", consumers("deploy/templates/mcp-service.yaml"))
        self.assertNotIn("control-panel-ui", consumers("deploy/templates/mcp-service.yaml"))
        for unit in deployments():
            self.assertFalse(
                any(
                    fnmatch.fnmatchcase("deploy/templates/mcp-service.yaml", p)
                    for p in unit.watchers
                )
            )

    def test_operator_handout_is_private_and_all_watches_are_directory_globs(self) -> None:
        from briareus_catalog import EXPORT

        owners = discover_services(ROOT)
        refresh(owners, check=True, images=True)
        exported = export_text(owners)
        self.assertTrue(EXPORT.is_relative_to(ROOT / ".local"))
        self.assertFalse((ROOT / "deploy/watch-paths.txt").exists())
        self.assertFalse((ROOT / "deploy/services.json").exists())
        self.assertEqual(
            exported.count("Compose Location: /docker-compose.coolify.yaml\n"), len(owners)
        )
        for owner in owners:
            directory = owner.directory.relative_to(ROOT).as_posix()
            self.assertEqual(owner.watch_paths(ROOT), (directory + "/**",))
            self.assertIn(f"Base Directory: /{directory}\n", exported)
            self.assertIn(f"Watch Paths:\n{directory}/**\n", exported)

    def test_package_copy_discovers_shared_imports_without_extending_owner_watch(self) -> None:
        import briareus_catalog as catalog

        def clear_caches() -> None:
            for function in (
                catalog.source_roots,
                catalog.packages,
                catalog.imports,
                catalog.source_packages,
            ):
                function.cache_clear()

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            deployment = root / "services/hands/nested/widget"
            owner = deployment / "src/widget"
            owner.mkdir(parents=True)
            (owner / "__init__.py").write_text("")
            (owner / "runtime.py").write_text("")
            (deployment / "pyproject.toml").write_text("[project]\nname = 'widget'\n")
            shared = root / "shared/contracts/feature/src/briareus_feature"
            shared.mkdir(parents=True)
            (shared / "__init__.py").write_text("")
            (shared / "contract.py").write_text("value = 1\n")
            (deployment / "docker-compose.yaml").write_text("services:\n  widget-mcp-hand: {}\n")
            dockerfile = deployment / "Dockerfile"
            dockerfile.write_text("FROM scratch\nENV ASGI_APP=widget.runtime:app\n")
            services = discover_services(root)
            self.assertEqual(len(services), 1)
            service = services[0]
            self.assertEqual(service.name, "widget")
            watch = ("services/hands/nested/widget/**",)
            clear_caches()
            try:
                with patch("briareus_catalog.ROOT", root):
                    refresh(services, check=False, images=True)
                    original = dockerfile.read_text()
                    (owner / "new_feature.py").write_text("")
                    refresh(services, check=True, images=True)
                    self.assertEqual(dockerfile.read_text(), original)
                    (owner / "new_feature.py").write_text(
                        "from briareus_feature.contract import value\n"
                    )
                    with self.assertRaisesRegex(
                        ValueError, "Regenerate Briareus deployment inputs"
                    ):
                        refresh(services, check=True, images=True)
                    refresh(services, check=False, images=True)
                    self.assertIn("shared/contracts/feature/**", dependency_paths(service))
                    self.assertEqual(service.watch_paths(root), watch)
                    self.assertIn(
                        "COPY shared/contracts/feature/src/briareus_feature "
                        "/app/src/briareus_feature",
                        dockerfile.read_text(),
                    )
                    (owner / "broken_import.py").write_text("from .missing_module import value\n")
                    with self.assertRaisesRegex(ValueError, "Unresolved first-party import"):
                        refresh(services, check=True, images=True)
            finally:
                clear_caches()

    def test_shared_identity_transport_only_selects_actual_identity_consumers(self) -> None:
        self.assertEqual(
            consumers("shared/contracts/identity/src/briareus_identity_contracts/gateway.py"),
            set(),
        )
        self.assertEqual(
            consumers("services/hands/web/playwright/src/main.rs"),
            {"playwright"},
        )

    def test_every_imported_local_source_is_owned_and_selected_by_ci(self) -> None:
        for service in discover_services(ROOT):
            dependencies = dependency_paths(service)
            for owner in service.source_owners:
                for path in source_closure(owner):
                    self.assertTrue(
                        any(fnmatch.fnmatchcase(path, pattern) for pattern in dependencies), path
                    )
            compose = service.compose.relative_to(ROOT).as_posix()
            self.assertTrue(fnmatch.fnmatchcase(compose, service.watch_paths(ROOT)[0]))
        owner = ROOT / "services/control-panel/api"
        self.assertTrue((owner / "migrations/postgresql/0001_initial.sql").is_file())
        self.assertTrue((owner / "migrations/sqlite/0001_initial.sql").is_file())
        self.assertFalse((owner / "pyproject.toml").exists())
        self.assertFalse((owner / "src/control_panel_api").exists())
        image = (owner / "Dockerfile").read_text()
        self.assertIn("cargo build --locked --release", image)
        self.assertNotIn("python", image.lower())

    def test_targeted_ci_keeps_renamed_owners_separate(self) -> None:
        for owner, path in (
            ("gateway", "services/gateway/src/main.rs"),
            (
                "control-panel-api",
                "services/control-panel/api/src/identity.rs",
            ),
            ("server", "services/hands/server/src/main.rs"),
            (
                "playwright",
                "services/hands/web/playwright/src/control.rs",
            ),
            ("github", "services/hands/svc/github/src/main.rs"),
            ("gitlab", "services/hands/svc/gitlab/src/main.rs"),
            ("coolify", "services/hands/infrastructure/coolify/src/mcp.rs"),
        ):
            with self.subTest(owner=owner):
                result = plan([path])
                self.assertFalse(result["full"])
                self.assertEqual(result["areas"], [owner])
        result = plan(["services/hands/web/playwright/docker-compose.yaml"])
        self.assertTrue(result["compose"])
        self.assertFalse(result["full"])

    def test_ci_selects_contracts_from_changed_owners_and_test_files(self) -> None:
        self.assertTrue(
            plan(["services/control-panel/api/tests/native_postgres.rs"])[
                "postgres"
            ]
        )
        self.assertFalse(plan(["services/control-panel/ui/src/app/App.vue"])["postgres"])
        full = plan(["uv.lock"])
        mypy_paths, ruff_paths = full["mypy_paths"], full["ruff_paths"]
        assert isinstance(mypy_paths, list)
        assert isinstance(ruff_paths, list)
        engine_source = "engines/serena/supervisor.py"
        self.assertIn(engine_source, mypy_paths)
        self.assertTrue((ROOT / engine_source).is_file())
        self.assertTrue(all((ROOT / path).is_dir() for path in mypy_paths if path != engine_source))
        self.assertIn("engines", ruff_paths)
        self.assertIn("services", ruff_paths)
        self.assertTrue(plan([engine_source])["full"])
        self.assertEqual(
            plan(["services/dependencies/chromium/Dockerfile"])["mypy_paths"],
            [],
        )
        self.assertTrue(plan(["services/control-panel/api/tests/native_storage.rs"])["postgres"])
        template = plan(["deploy/templates/mcp-service.yaml"])
        self.assertTrue(template["compose"])
        self.assertTrue(
            {
                "test_briareus_deployment_boundaries",
                "test_briareus_image_packaging",
                "test_briareus_mcp_templates",
            }.issubset(template["contract_modules"])
        )
        self.assertEqual(
            plan(["services/control-panel/ui/src/app/App.vue"])["contract_modules"], []
        )

    def test_ci_shared_changes_select_disjoint_source_roots_without_test_fixtures(self) -> None:
        owner = "shared/contracts/identity"
        result = plan(
            [
                owner + "/src/briareus_identity_contracts/gateway.py",
                "services/control-panel/api/tests/native_storage.rs",
                "shared/cache/src/briareus_cache/cache.py",
            ]
        )
        paths = result["mypy_paths"]
        assert isinstance(paths, list)
        self.assertEqual(paths.count(owner + "/src"), 1)
        self.assertIn("shared/cache/src", paths)
        self.assertTrue(all((ROOT / path).is_dir() for path in paths))
        for path in paths:
            self.assertFalse(any(path.startswith(other + "/") for other in paths if path != other))
        self.assertTrue(result["postgres"])

    def test_signoz_native_owner_and_deployment_validation(self) -> None:
        source = "services/hands/observability/signoz/"
        result = plan(["shared/hand-core/src/accounts.rs", source + "src/signoz.rs"])
        self.assertFalse(result["full"])
        self.assertEqual(result["areas"], ["signoz"])
        self.assertFalse(result["compose"])
        self.assertEqual(result["mypy_paths"], [])
        self.assertTrue(plan([source + "docker-compose.yaml"])["compose"])
        self.assertTrue(plan([".github/workflows/signoz.yaml"])["full"])

    def test_signoz_compose_has_no_public_port_or_unrelated_copies(self) -> None:
        import yaml

        owner = ROOT / "services/hands/observability/signoz"
        payload = yaml.safe_load((owner / "docker-compose.yaml").read_text())
        unit = payload["services"]["signoz-mcp-hand"]
        self.assertNotIn("ports", unit)
        self.assertTrue(unit["read_only"])
        self.assertEqual(unit["cap_drop"], ["ALL"])
        self.assertIn("briareus-private", unit["networks"])
        self.assertIn("BRIAREUS_SERVICE_TOKEN", unit["environment"])
        self.assertIn("healthcheck", unit)
        self.assertEqual(
            [x.directory for x in discover_services(ROOT) if x.name == "signoz"],
            [owner],
        )
        dockerfile = (owner / "Dockerfile").read_text()
        for line in dockerfile.splitlines():
            if line.startswith("COPY ") and "--from=" not in line:
                self.assertTrue((ROOT / line.split()[1]).exists(), line)

    def test_ci_full_and_shared_fixture_plans_name_every_existing_suite(self) -> None:
        from ci_plan import all_contracts

        expected = list(all_contracts())
        self.assertTrue(expected)
        for paths in (
            ["uv.lock"],
            ["tests/support/zitadel_test_support.py"],
            [".github/workflows/ci.yaml"],
        ):
            with self.subTest(paths=paths):
                self.assertEqual(sorted(plan(paths)["contract_modules"]), expected)
