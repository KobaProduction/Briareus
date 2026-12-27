use briareus_compose::{
    coolify_model, materialize, object, owner_paths, parse, read, render, resolve,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}
fn owners() -> Vec<PathBuf> {
    owner_paths(&root().join("services")).unwrap()
}
fn values(v: &Value) -> Vec<&Value> {
    v.as_array().map(|a| a.iter().collect()).unwrap_or_default()
}
fn mount(v: &Value) -> (String, String, String, bool) {
    if let Some(s) = v.as_str() {
        let (source, target) = s.split_once(':').unwrap();
        return (source.into(), target.into(), "volume".into(), false);
    }
    (
        v["source"].as_str().unwrap().into(),
        v["target"].as_str().unwrap().into(),
        v["type"].as_str().unwrap_or("volume").into(),
        v["read_only"].as_bool().unwrap_or(false),
    )
}
fn mounts(service: &Value) -> Vec<(String, String, String, bool)> {
    values(&service["volumes"]).into_iter().map(mount).collect()
}
fn mapping_or_empty(v: &Value) -> BTreeMap<String, Value> {
    if v.is_null() {
        return BTreeMap::new();
    }
    object(v)
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

#[test]
fn every_owned_entrypoint_is_current_and_round_trips() {
    let root = root();
    let paths = owners();
    assert!(paths.len() >= 15);
    assert_eq!(materialize(&root, true).unwrap(), paths.len());
    for path in paths {
        let expected = render(&root, &path).unwrap();
        let generated = path.with_file_name("docker-compose.coolify.yaml");
        assert_eq!(fs::read_to_string(&generated).unwrap(), expected);
        assert_eq!(
            parse(&expected).unwrap(),
            coolify_model(resolve(&root, &path).unwrap()).unwrap()
        );
    }
}

type SharedVolumeNames = BTreeMap<String, BTreeSet<String>>;
type WorkspaceMount = (String, String, String, bool);

// Browser volumes are checked per provider because their physical names must differ.
const SHARED_VOLUMES: [&str; 1] = ["workspace"];

#[test]
fn volume_names_workspace_paths_and_external_ownership() {
    let mut shared = SharedVolumeNames::new();
    let mut consumers = BTreeSet::new();
    for path in owners() {
        let generic = resolve(&root(), &path).unwrap();
        let model = read(&path.with_file_name("docker-compose.coolify.yaml")).unwrap();
        assert_owner_volumes(&path, &generic, &model, &mut shared);
        assert_owner_workspace_mounts(&generic, &model, &mut consumers);
    }
    assert_shared_volume_names(&shared);
    assert_workspace_consumers(consumers);
}

fn assert_owner_volumes(
    path: &Path,
    generic: &Value,
    model: &Value,
    shared: &mut SharedVolumeNames,
) {
    let original = mapping_or_empty(&generic["volumes"]);
    let deployed = mapping_or_empty(&model["volumes"]);
    assert_eq!(
        original.keys().collect::<Vec<_>>(),
        deployed.keys().collect::<Vec<_>>()
    );
    for (name, volume) in deployed {
        assert_owner_volume(path, &name, &volume, &original[&name], shared);
    }
}

fn assert_owner_volume(
    path: &Path,
    name: &str,
    volume: &Value,
    original: &Value,
    shared: &mut SharedVolumeNames,
) {
    let physical = volume["name"].as_str().unwrap();
    if let Some(provider_name) = provider_volume_name(path, name) {
        assert_provider_volume(volume, original, physical, provider_name);
        return;
    }
    assert_canonical_volume_name(physical);
    let mut expected = normalized_generic_volume(original);
    if SHARED_VOLUMES.contains(&name) {
        record_shared_volume(shared, name, physical, volume);
        expected["external"] = json!(true);
    } else {
        assert!(!volume["external"].as_bool().unwrap_or(false));
    }
    assert_eq!(volume, &expected);
}

fn assert_provider_volume(volume: &Value, original: &Value, physical: &str, expected: &str) {
    assert_eq!(volume["external"], true);
    assert_eq!(physical, expected);
    assert_eq!(volume["external"], original["external"]);
    assert_eq!(
        physical,
        original["name"]
            .as_str()
            .unwrap()
            .replace("${DEPLOYMENT_ENVIRONMENT:?}", "${DEPLOYMENT_ENVIRONMENT}")
    );
}

fn record_shared_volume(
    shared: &mut SharedVolumeNames,
    name: &str,
    physical: &str,
    volume: &Value,
) {
    assert_eq!(volume["external"], true);
    assert!(!physical.contains("local"));
    shared
        .entry(name.into())
        .or_default()
        .insert(physical.into());
}

fn provider_volume_name(path: &Path, name: &str) -> Option<&'static str> {
    match (path.parent()?.file_name()?.to_str()?, name) {
        ("ghidra", "ghidra-projects") => Some("${GHIDRA_PROJECTS_VOLUME}"),
        ("ghidra", "ghidra-control") => Some("${GHIDRA_DATA_VOLUME}"),
        ("serena", "serena-state") => Some("${SERENA_STATE_VOLUME}"),
        ("playwright", "browser-profile") => Some("briareus-v1-chromium-profile"),
        ("playwright", "browser-transfers") => Some("briareus-v1-chromium-files"),
        // Preflight Chromium owns isolated storage; never mount live Playwright volumes.
        ("chromium", "browser-profile") => {
            Some("briareus-v1-${DEPLOYMENT_ENVIRONMENT}-chromium-provider-browser")
        }
        ("chromium", "browser-transfers") => {
            Some("briareus-v1-${DEPLOYMENT_ENVIRONMENT}-chromium-provider-transfers")
        }
        ("chromium", "workspace") => {
            Some("briareus-v1-${DEPLOYMENT_ENVIRONMENT}-chromium-provider-workspace")
        }
        _ => None,
    }
}

fn assert_canonical_volume_name(physical: &str) {
    let suffix = physical
        .strip_prefix("briareus-v1-${DEPLOYMENT_ENVIRONMENT}-")
        .expect("canonical volume name");
    assert!(
        !suffix.is_empty()
            && suffix
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    );
}

fn normalized_generic_volume(original: &Value) -> Value {
    let mut expected = original.clone();
    expected["name"] = json!(
        expected["name"]
            .as_str()
            .unwrap()
            .replace("${DEPLOYMENT_ENVIRONMENT:?}", "${DEPLOYMENT_ENVIRONMENT}")
    );
    expected
}

fn assert_owner_workspace_mounts(generic: &Value, model: &Value, consumers: &mut BTreeSet<String>) {
    for (name, service) in object(&model["services"]).unwrap() {
        let expected = expected_workspace_mounts(&generic["services"][name]);
        assert_eq!(mounts(service), expected, "{name}");
        assert_deployment_namespace(name, service, generic, model);
        if matches!(name.as_str(), "playwright-mcp-hand" | "chromium-provider") {
            assert_browser_mounts(model, &expected);
        }
        if expected.iter().any(is_writable_workspace) {
            consumers.insert(name.as_str().to_owned());
            assert_workspace_environment(service);
        }
    }
}

fn assert_deployment_namespace(name: &str, service: &Value, generic: &Value, model: &Value) {
    if name == "clickhouse" {
        // ClickHouse scopes its persistent data by environment at Compose interpolation time.
        assert_eq!(
            generic["volumes"]["clickhouse-data"]["name"],
            "briareus-v1-${DEPLOYMENT_ENVIRONMENT:?}-clickhouse"
        );
        assert_eq!(
            model["volumes"]["clickhouse-data"]["name"],
            "briareus-v1-${DEPLOYMENT_ENVIRONMENT}-clickhouse"
        );
    } else {
        assert_eq!(
            service["environment"]["DEPLOYMENT_ENVIRONMENT"], "${DEPLOYMENT_ENVIRONMENT:?}",
            "{name}"
        );
    }
}

fn assert_browser_mounts(model: &Value, mounts: &[WorkspaceMount]) {
    for (name, path) in [
        ("browser-profile", "/browser"),
        ("browser-transfers", "/tmp/briareus-browser-transfers"),
    ] {
        assert_eq!(model["volumes"][name]["external"], true, "{name}");
        assert!(
            mounts.contains(&(name.into(), path.into(), "volume".into(), false)),
            "{name} at {path}"
        );
    }
}

fn expected_workspace_mounts(service: &Value) -> Vec<WorkspaceMount> {
    mounts(service)
        .into_iter()
        .map(|mut mount| {
            if mount.0 == "workspace" && mount.1 == "${SERVER_MOUNT_PATH:-/workspace}" {
                mount.1 = "/workspace".into();
            }
            mount
        })
        .collect()
}

fn is_writable_workspace(mount: &WorkspaceMount) -> bool {
    mount.0 == "workspace" && mount.1 == "/workspace" && mount.2 == "volume" && !mount.3
}

fn assert_workspace_environment(service: &Value) {
    assert_eq!(service["environment"]["SERVER_MOUNT_PATH"], "/workspace");
    if service["environment"]
        .get("BROWSER_DOWNLOADS_PATH")
        .is_some()
    {
        assert_eq!(
            service["environment"]["BROWSER_DOWNLOADS_PATH"],
            "/workspace/browser/downloads"
        );
    }
}

fn assert_shared_volume_names(shared: &SharedVolumeNames) {
    assert_eq!(
        shared.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        BTreeSet::from(SHARED_VOLUMES)
    );
    assert!(shared.values().all(|names| names.len() == 1));
}

fn assert_workspace_consumers(consumers: BTreeSet<String>) {
    assert_eq!(
        consumers,
        BTreeSet::from(
            [
                "control-panel-api",
                "chromium-provider",
                "github-mcp-hand",
                "gitlab-mcp-hand",
                "server-mcp-hand",
                "playwright-mcp-hand",
                "ghidra-mcp-hand"
            ]
            .map(str::to_owned)
        )
    );
}

#[test]
fn destination_and_public_route_are_not_duplicated() {
    let mut routes = vec![];
    for path in owners() {
        let model = read(&path.with_file_name("docker-compose.coolify.yaml")).unwrap();
        assert_portable_destination(&model, &mut routes);
    }
    assert_eq!(
        routes,
        vec![
            ("gateway".into(), "SERVICE_URL_GATEWAY_8000".into()),
            (
                "skills-manager-mcp-hand".into(),
                "SERVICE_URL_SKILLS_MANAGER_MCP_HAND_8001".into()
            )
        ]
    );
}

fn assert_portable_destination(model: &Value, routes: &mut Vec<(String, String)>) {
    assert!(model.get("secrets").is_none());
    assert!(model["networks"].get("briareus-private").is_none());
    for (name, service) in object(&model["services"]).unwrap() {
        assert!(service.get("ports").is_none() && service.get("secrets").is_none());
        collect_service_routes(name, service, routes);
        assert_portable_build_arguments(service);
    }
}

fn collect_service_routes(name: &str, service: &Value, routes: &mut Vec<(String, String)>) {
    for key in object(&service["environment"]).unwrap().keys() {
        assert!(!key.ends_with("_FILE"));
        if key.starts_with("SERVICE_URL_") && key != "SERVICE_URL_GATEWAY" {
            routes.push((name.into(), key.clone()));
        }
    }
}

fn assert_portable_build_arguments(service: &Value) {
    let Some(build) = service.get("build").and_then(Value::as_object) else {
        return;
    };
    assert!(
        build
            .get("args")
            .and_then(|a| a.get("BRIAREUS_RUNTIME_BASE"))
            .is_none()
    );
    let text = serde_json::to_string(build).unwrap();
    assert!(!text.contains("BRIAREUS_GHIDRA_SOURCE_DIR") && !text.contains("BRIAREUS_SOURCE_DIR"));
}
#[test]
fn identity_inputs_remain_owned_by_gateway() {
    let root = root();
    let api = read(&root.join("services/control-panel/api/docker-compose.coolify.yaml")).unwrap();
    assert_panel_identity_inputs(&api);
    let gateway = read(&root.join("services/gateway/docker-compose.coolify.yaml")).unwrap();
    assert_gateway_identity_inputs(&gateway);
}

fn assert_panel_identity_inputs(model: &Value) {
    let env = object(&model["services"]["control-panel-api"]["environment"]).unwrap();
    assert_eq!(env["BRIAREUS_SERVICE_TOKEN"], "${BRIAREUS_SERVICE_TOKEN:?}");
    assert!(!env.keys().any(|k| {
        ["OIDC_", "MCP_OAUTH_", "ZITADEL_", "MACHINE_OAUTH_"]
            .iter()
            .any(|p| k.starts_with(p))
    }));
    for k in [
        "CONTROL_PANEL_PUBLIC_BASE_URL",
        "MCP_PUBLIC_BASE_URL",
        "BRIAREUS_NODE_ID",
        "CONTROL_PANEL_SESSION_SECRET",
    ] {
        assert!(!env.contains_key(k));
    }
}

fn assert_gateway_identity_inputs(model: &Value) {
    let env = object(&model["services"]["gateway"]["environment"]).unwrap();
    assert_eq!(env["SERVICE_URL_GATEWAY"], "${SERVICE_URL_GATEWAY}");
    assert_eq!(env["OIDC_ISSUER_URL"], "${OIDC_ISSUER_URL:?}");
    for k in [
        "MCP_PUBLIC_BASE_URL",
        "MCP_ALLOWED_HOSTS",
        "MCP_ALLOWED_ORIGINS",
        "OAUTH_ENABLED",
        "OIDC_ALLOW_LOCAL_HTTP",
    ] {
        assert!(!env.contains_key(k));
    }
}

#[test]
fn appium_hand_has_no_control_panel_runtime_environment_or_dependency() {
    let root = root();
    let owner = root.join("services/hands/appium/docker-compose.yaml");
    let generic = read(&owner).unwrap();
    let expanded = resolve(&root, &owner).unwrap();
    let deployed = read(&root.join("services/hands/appium/docker-compose.coolify.yaml")).unwrap();
    assert_eq!(deployed, coolify_model(expanded.clone()).unwrap());

    for (stage, model) in [
        ("owner", generic),
        ("resolved", expanded),
        ("coolify", deployed),
    ] {
        assert_standalone_appium(&model["services"]["appium-mcp-hand"], stage);
    }
}

fn assert_standalone_appium(service: &Value, stage: &str) {
    let env = object(&service["environment"]).unwrap();
    assert_appium_service_environment(env, stage);
    assert!(
        service.get("depends_on").is_none(),
        "{stage}: independent startup"
    );
    assert!(
        service.get("extends").is_none(),
        "{stage}: no inherited panel inputs"
    );
    assert_appium_discovery_environment(env, stage);
    assert_appium_lifecycle(service, stage);
}

fn assert_appium_service_environment(env: &briareus_compose::Object, stage: &str) {
    // A shared service credential authenticates inbound Panel-to-Hand
    // management traffic. It is not a dependency on Panel availability.
    assert_eq!(
        env.get("BRIAREUS_SERVICE_TOKEN"),
        Some(&json!("${BRIAREUS_SERVICE_TOKEN:?}"))
    );
    for forbidden in [
        "CONTROL_PANEL_URL",
        "CONTROL_PANEL_UI_URL",
        "APPIUM_MANAGEMENT_TOKEN",
        "PANEL_API_URL",
    ] {
        assert!(
            !env.contains_key(forbidden),
            "{stage}: Appium must not receive {forbidden}"
        );
    }
}

fn assert_appium_discovery_environment(env: &briareus_compose::Object, stage: &str) {
    assert_eq!(
        env.get("RUST_MCP_DISCOVERY_ENABLED"),
        Some(&json!("true")),
        "{stage}: keep independent service discovery"
    );
    assert_eq!(
        env.get("VALKEY_URL"),
        Some(&json!("redis://valkey:6379/0")),
        "{stage}: retain private discovery"
    );
}

fn assert_appium_lifecycle(service: &Value, stage: &str) {
    assert_eq!(
        service["restart"], "unless-stopped",
        "{stage}: keep standalone lifecycle"
    );
    assert!(
        service["healthcheck"]["test"].is_array(),
        "{stage}: retain standalone healthcheck"
    );
}

fn assert_appium_compose_without_seed(model: &Value) {
    let service = &model["services"]["appium-mcp-hand"];
    let mounted = mounts(service);
    assert!(mounted.iter().all(|(source, target, _, _)| {
        !source.contains("profiles.json") && !target.contains("profiles.json")
    }));
    assert!(
        mounted
            .iter()
            .any(|(_, target, kind, _)| { target == "/var/lib/appium-hand" && kind == "volume" })
    );
    assert!(service["environment"].get("APPIUM_PROFILES_PATH").is_none());
}
#[test]
fn appium_registry_uses_postgresql_without_legacy_file_mount() {
    let root = root();
    let owner = root.join("services/hands/appium/docker-compose.yaml");
    for model in [
        read(&owner).unwrap(),
        resolve(&root, &owner).unwrap(),
        read(&root.join("services/hands/appium/docker-compose.coolify.yaml")).unwrap(),
    ] {
        assert_appium_compose_without_seed(&model);
    }
}
#[test]
fn valkey_is_ram_only_and_retains_previous_disk_volume() {
    let root = root();
    let path = root.join("services/dependencies/docker-compose.yaml");
    let generic = read(&path).unwrap();
    let models = [generic.clone(), coolify_model(generic).unwrap()];
    for model in models {
        let valkey = &model["services"]["valkey"];
        assert_valkey_ram_storage(valkey);
        assert_valkey_volume_and_identity(&model, valkey);
        assert_other_dependency_storage(&model);
    }
}

fn assert_valkey_ram_storage(valkey: &Value) {
    let command = valkey["command"][2].as_str().unwrap();
    assert!(command.contains(r#"exec valkey-server --appendonly no --save "" --dir /run/valkey --aclfile /tmp/briareus-valkey.acl"#));
    assert_eq!(
        valkey["tmpfs"],
        json!(["/run/valkey:rw,noexec,nosuid,nodev,size=16m,mode=1777"])
    );
    assert_eq!(
        mounts(valkey),
        vec![("valkey-data".into(), "/data".into(), "volume".into(), true)]
    );
}

fn assert_valkey_volume_and_identity(model: &Value, valkey: &Value) {
    assert!(
        model["volumes"]["valkey-data"]["name"]
            .as_str()
            .unwrap()
            .ends_with("-valkey")
    );
    assert_eq!(valkey["user"], "valkey");
    assert!(valkey.get("ports").is_none());
}

fn assert_other_dependency_storage(model: &Value) {
    assert_eq!(
        model["services"]["postgres"]["volumes"],
        json!(["postgres-data:/var/lib/postgresql/data"])
    );
    assert!(model["services"].get("chromium").is_none());
    let volumes = object(&model["volumes"]).unwrap();
    assert_eq!(
        volumes.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        BTreeSet::from(["valkey-data", "postgres-data", "clickhouse-data"])
    );
    assert_clickhouse_service(&model["services"]["clickhouse"]);
}

fn assert_clickhouse_service(service: &Value) {
    assert_eq!(service["build"]["context"], "./clickhouse");
    assert_eq!(
        service["volumes"],
        json!(["clickhouse-data:/var/lib/clickhouse"])
    );
    assert!(service.get("ports").is_none());
    assert_eq!(service["cpus"], "2.0");
    assert_eq!(service["mem_limit"], "1024m");
    assert_eq!(service["memswap_limit"], "1024m");
    assert_clickhouse_runtime(service);
}

fn assert_clickhouse_runtime(service: &Value) {
    let env = &service["environment"];
    assert_eq!(env["CLICKHOUSE_PASSWORD"], "${CLICKHOUSE_PASSWORD:?}");
    assert_eq!(env["CLICKHOUSE_SKIP_USER_SETUP"], "1");
    assert_eq!(env["CLICKHOUSE_ALWAYS_RUN_INITDB_SCRIPTS"], "1");
    assert_eq!(
        service["logging"]["options"],
        json!({"max-size":"5m","max-file":"3"})
    );
    let check = service["healthcheck"]["test"].to_string();
    assert!(check.contains("briareus_history.mcp_metrics_5m"));
    assert!(!check.contains("PASSWORD"));
}

#[test]
fn rendering_does_not_mutate_generic_model() {
    let generic = read(&root().join("services/dependencies/docker-compose.yaml")).unwrap();
    let before = generic.clone();
    coolify_model(generic.clone()).unwrap();
    assert_eq!(generic, before);
}
#[test]
fn flattened_github_keeps_build_paths_and_required_inputs() {
    let root = root();
    let model = coolify_model(
        resolve(
            &root,
            &root.join("services/hands/svc/github/docker-compose.yaml"),
        )
        .unwrap(),
    )
    .unwrap();
    let service = &model["services"]["github-mcp-hand"];
    assert!(model.get("name").is_none() && service.get("extends").is_none());
    assert_github_environment(&service["environment"]);
    assert_github_build_paths(service);
}

fn assert_github_environment(env: &Value) {
    for key in [
        "BRIAREUS_SERVICE_TOKEN",
        "VALKEY_PASSWORD",
        "DEPLOYMENT_ENVIRONMENT",
    ] {
        assert_eq!(env[key], format!("${{{key}:?}}"));
    }
    assert_eq!(env["SERVER_MOUNT_PATH"], "/workspace");
}

fn assert_github_build_paths(service: &Value) {
    assert_eq!(service["build"]["context"], "../../../..");
    assert_eq!(
        service["build"]["dockerfile"],
        "services/hands/svc/github/Dockerfile"
    );
    assert_eq!(service["volumes"][0]["target"], "/workspace");
    assert_eq!(service["healthcheck"]["retries"], 20);
}
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "briareus-compose-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn template_resolution_ignores_env_files_and_preserves_interpolation() {
    let fixture = Fixture::new();
    let model = resolve_template_fixture(&fixture.0);
    assert_eq!(model["services"]["provider"]["restart"], "unless-stopped");
    assert_eq!(model["services"]["provider"]["environment"]["TZ"], "UTC");
    assert_eq!(
        model["services"]["provider"]["environment"]["VALKEY_PASSWORD"],
        "${VALKEY_PASSWORD:?}"
    );
    assert_list_environment_is_explicit();
}

fn resolve_template_fixture(directory: &Path) -> Value {
    fs::write(
        directory.join(".env"),
        "UNTERMINATED=\"not-a-valid-env-file\n",
    )
    .unwrap();
    let path = directory.join("docker-compose.yaml");
    fs::write(&path,format!("services:\n  provider:\n    extends:\n      file: {}\n      service: mcp-service\n    image: example.test/provider:test\n    environment:\n      TZ: UTC\nnetworks:\n  briareus-private:\n    external: true\n",root().join("deploy/templates/mcp-service.yaml").display())).unwrap();
    coolify_model(resolve(&root(), &path).unwrap()).unwrap()
}

fn assert_list_environment_is_explicit() {
    // Exercise a list environment too; unset entries must not be inherited.
    let model =
        coolify_model(parse("services:\n  a:\n    environment: [A=value]\n").unwrap()).unwrap();
    assert_eq!(model["services"]["a"]["environment"]["A"], "value");
    assert!(coolify_model(parse("services:\n  a:\n    environment: [A]\n").unwrap()).is_err());
}
#[test]
fn bad_sources_and_stale_outputs_fail_closed() {
    let fixture = Fixture::new();
    let path = fixture.0.join("docker-compose.yaml");
    assert_bad_template_sources(&fixture.0, &path);
    assert_bad_compose_models();
    assert_stale_generated_output(&fixture.0);
}

fn assert_bad_template_sources(directory: &Path, path: &Path) {
    for content in [
        "services: {}\n",
        "services:\n  a:\n    extends:\n      file: missing.yaml\n      service: base\n",
        "services:\n  a:\n    extends: string\n",
    ] {
        fs::write(path, content).unwrap();
        assert!(resolve(directory, path).is_err());
    }
    assert_nested_extends_is_rejected(directory, path);
}

fn assert_nested_extends_is_rejected(directory: &Path, path: &Path) {
    fs::write(
        directory.join("base.yaml"),
        "services:\n  base:\n    extends:\n      file: other.yaml\n      service: other\n",
    )
    .unwrap();
    fs::write(
        path,
        "services:\n  a:\n    extends:\n      file: base.yaml\n      service: base\n",
    )
    .unwrap();
    assert!(resolve(directory, path).is_err());
}

fn assert_bad_compose_models() {
    assert!(parse("services: {}\n---\nservices: {}\n").is_err());
    assert!(parse("1: value\n").is_err());
    assert!(
        coolify_model(parse("services: {a: {}}\nvolumes: {workspace: {}}\n").unwrap()).is_err()
    );
}

fn assert_stale_generated_output(directory: &Path) {
    let owner = directory.join("services/a");
    fs::create_dir_all(&owner).unwrap();
    fs::write(
        owner.join("docker-compose.yaml"),
        "services:\n  a:\n    image: example.test/a\n",
    )
    .unwrap();
    assert!(materialize(directory, true).is_err());
    assert_eq!(materialize(directory, false).unwrap(), 1);
    assert_eq!(materialize(directory, true).unwrap(), 1);
    fs::write(owner.join("docker-compose.coolify.yaml"), "stale: true\n").unwrap();
    assert!(materialize(directory, true).is_err());
}

#[test]
fn portable_validation_covers_all_owned_and_fixture_models_without_docker() {
    use briareus_compose::{compose_paths, validate};
    let root = root();
    let paths = compose_paths(&root).unwrap();
    let expected =
        1 + owners().len() * 2 + owner_paths(&root.join("tests/fixtures")).unwrap().len();
    assert_portable_entrypoints(&root, &paths, expected);
    assert_eq!(validate(&root).unwrap(), expected);
    assert_portable_cli_without_tools(&root, expected);
}

fn assert_portable_entrypoints(root: &Path, paths: &[PathBuf], expected: usize) {
    assert_eq!(paths.len(), expected);
    assert_eq!(paths.iter().collect::<BTreeSet<_>>().len(), expected);
    assert!(paths.contains(&root.join("docker-compose.yaml")));
    assert!(paths.contains(&root.join("tests/fixtures/zitadel/docker-compose.yaml")));
}

fn compose_cli_binary() -> PathBuf {
    option_env!("CARGO_BIN_EXE_briareus-compose")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join(format!("briareus-compose{}", std::env::consts::EXE_SUFFIX))
        })
}

fn assert_portable_cli_without_tools(root: &Path, expected: usize) {
    // Launch the real CLI with no Docker (or other executable) on PATH.
    let binary = compose_cli_binary();
    let output = std::process::Command::new(binary)
        .current_dir(root)
        .env_clear()
        .env("PATH", "")
        .arg("--validate")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains(&format!("validated {expected} Compose entrypoints"))
    );
}

#[test]
fn explicit_docker_conformance_is_config_only_for_every_entrypoint() {
    let root = root();
    for path in briareus_compose::compose_paths(&root).unwrap() {
        assert_docker_config_command(&root, &path);
    }
}

fn assert_docker_config_command(root: &Path, path: &Path) {
    let cmd = briareus_compose::docker_config_command(root, path);
    assert_eq!(cmd.get_program(), "docker");
    assert_eq!(cmd.get_current_dir(), Some(root));
    let args: Vec<_> = cmd.get_args().collect();
    assert_eq!(args[0], "compose");
    assert_eq!(args[1], "--file");
    assert_eq!(args[2], path.as_os_str());
    assert_eq!(
        args[3..],
        [
            "config",
            "--no-interpolate",
            "--no-env-resolution",
            "--no-path-resolution",
            "--quiet"
        ]
    );
}

#[test]
fn actual_reference_outside_owned_scope_is_rejected() {
    let fixture = Fixture::new();
    let outside = Fixture::new();
    let base = outside.0.join("base.yaml");
    fs::write(&base, "services:\n  base:\n    image: fixture:test\n").unwrap();
    let path = fixture.0.join("docker-compose.yaml");
    fs::write(
        &path,
        format!(
            "services:\n  a:\n    extends:\n      file: {}\n      service: base\n",
            base.display()
        ),
    )
    .unwrap();
    assert_outside_reference_rejected(&fixture.0, &path);
}

fn assert_outside_reference_rejected(directory: &Path, path: &Path) {
    assert!(
        resolve(directory, path)
            .unwrap_err()
            .to_string()
            .contains("escapes repository")
    );
}

#[cfg(unix)]
#[test]
fn docker_mode_invokes_only_config_and_propagates_failure() {
    let root = root();
    let fixture = Fixture::new();
    let docker = fixture.0.join("docker");
    let log = fixture.0.join("calls");
    write_docker_mock(&docker);
    let binary = compose_cli_binary();
    let run = |status| run_mock_docker(&binary, &root, &fixture.0, &log, status);
    assert!(run("0").status.success());
    assert_docker_calls(&root, &log);
    fs::write(&log, "").unwrap();
    assert!(!run("1").status.success());
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);
}

#[cfg(unix)]
fn write_docker_mock(docker: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(
        docker,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$CALL_LOG\"\nexit \"${MOCK_STATUS:-0}\"\n",
    )
    .unwrap();
    fs::set_permissions(docker, fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
fn run_mock_docker(
    binary: &Path,
    root: &Path,
    directory: &Path,
    log: &Path,
    status: &str,
) -> std::process::Output {
    std::process::Command::new(binary)
        .current_dir(root)
        .env_clear()
        .env("PATH", directory)
        .env("CALL_LOG", log)
        .env("MOCK_STATUS", status)
        .arg("--validate-docker")
        .output()
        .unwrap()
}

#[cfg(unix)]
fn assert_docker_calls(root: &Path, log: &Path) {
    let paths = briareus_compose::compose_paths(root).unwrap();
    let expected = paths.iter().map(|path| format!("compose --file {} config --no-interpolate --no-env-resolution --no-path-resolution --quiet", path.display())).collect::<Vec<_>>();
    let actual = fs::read_to_string(log).unwrap();
    assert_eq!(
        actual.lines().collect::<Vec<_>>(),
        expected.iter().map(String::as_str).collect::<Vec<_>>()
    );
}

#[test]
fn serena_hand_preserves_shared_private_state_without_owning_upstream_python() {
    let root = root();
    let hand = read(&root.join("services/hands/serena/docker-compose.coolify.yaml")).unwrap();
    let adapter = &hand["services"]["serena-mcp-hand"];
    assert_eq!(adapter["user"], "1000:1000");
    assert_eq!(hand["volumes"]["serena-state"]["external"], true);
    assert_eq!(
        hand["volumes"]["serena-state"]["name"],
        "${SERENA_STATE_VOLUME}"
    );
    assert!(mounts(adapter).iter().any(|m| m.0 == "workspace" && m.3));
    assert!(
        mounts(adapter)
            .iter()
            .any(|m| m.0 == "serena-state" && !m.3)
    );
    let recipe = fs::read_to_string(root.join("services/hands/serena/Dockerfile")).unwrap();
    assert!(recipe.contains("briareus-serena"));
    assert!(recipe.contains("! command -v python"));
}
