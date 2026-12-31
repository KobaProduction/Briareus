use super::configuration::{ensure_owner_encryption_key, local_state};
use super::server_home::HOME_PREFLIGHT;
use super::*;
use std::{os::unix::fs::PermissionsExt, sync::Mutex};
type CommandLog = (Vec<String>, Vec<(String, String)>);
struct Fake {
    calls: Mutex<Vec<CommandLog>>,
    volume_names: String,
    active: bool,
}
impl Default for Fake {
    fn default() -> Self {
        Self {
            calls: Mutex::new(vec![]),
            volume_names: String::new(),
            active: false,
        }
    }
}
impl Runner for Fake {
    fn run(&self, args: &[String], additions: &[(&str, &str)]) -> Result<()> {
        self.calls.lock().unwrap().push((
            args.to_vec(),
            additions
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
        ));
        Ok(())
    }
    fn output(&self, args: &[String]) -> Result<String> {
        self.calls.lock().unwrap().push((args.to_vec(), vec![]));
        if args.iter().any(|a| a == "volume") {
            return Ok(self.volume_names.clone());
        }
        Ok(if self.active {
            "old-writer".into()
        } else {
            String::new()
        })
    }
    fn success(&self, _args: &[String]) -> Result<bool> {
        Ok(true)
    }
}
fn fixture() -> (tempfile::TempDir, Local<Fake>) {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join(".local")).unwrap();
    let local = Local::open(root, Fake::default()).unwrap();
    (dir, local)
}
#[test]
fn environment_defaults_preserve_exact_existing_credentials_and_are_repeatable() {
    let (_dir, local) = fixture();
    fs::create_dir_all(&local.state).unwrap();
    let path = local.runtime();
    fs::write(&path,"# retained\nBRIAREUS_SERVICE_TOKEN=fixture=exact\nOTEL_ENDPOINT=https://collector.test\nOTEL_BEARER_TOKEN=retain=exact\n").unwrap();
    ensure_deployment_environment(&path).unwrap();
    let first = fs::read(&path).unwrap();
    ensure_deployment_environment(&path).unwrap();
    assert_eq!(fs::read(&path).unwrap(), first);
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .starts_with("# retained\n")
    );
    let values = runtime_values(&path).unwrap();
    assert_eq!(values["OTEL_BEARER_TOKEN"], "retain=exact");
    assert_eq!(values["DEPLOYMENT_ENVIRONMENT"], "development");
    assert_eq!(values["OTEL_NAMESPACE"], "briareus");
}
#[test]
fn retired_and_invalid_configuration_never_rewrite_secrets() {
    let (_dir, local) = fixture();
    fs::create_dir_all(&local.state).unwrap();
    let path = local.runtime();
    for key in [
        "CONTROL_PANEL_SERVICE_TOKEN",
        "OTLP_BEARER_TOKEN",
        "ZITADEL_ISSUER_URL",
    ] {
        assert_retired_key_unchanged(&path, key);
    }
    assert_invalid_environment_unchanged(&path, &local.state);
}

fn assert_invalid_environment_unchanged(path: &Path, state: &Path) {
    fs::write(path, "DEPLOYMENT_ENVIRONMENT=local\n").unwrap();
    let before = fs::read(path).unwrap();
    assert!(ensure_deployment_environment(path).is_err());
    assert_eq!(fs::read(path).unwrap(), before);
    let config = json!({"environment_aliases":{"old":"new"}});
    assert!(preserve_configuration(path, &config, state).is_err());
}

fn assert_retired_key_unchanged(path: &Path, key: &str) {
    fs::write(
        path,
        format!("{key}=fixture\nBRIAREUS_SERVICE_TOKEN=unchanged\n"),
    )
    .unwrap();
    let before = fs::read(path).unwrap();
    assert!(
        ensure_deployment_environment(path)
            .unwrap_err()
            .to_string()
            .contains(key)
    );
    assert_eq!(fs::read(path).unwrap(), before);
}

#[test]
fn private_state_does_not_escape_ignored_local_root() {
    let (dir, _) = fixture();
    let root = dir.path();
    assert!(local_state(root, &json!({"state_directory":"../../outside"})).is_err());
    assert!(local_state(root, &json!({"state_directory":"/workspace/secret"})).is_err());
    assert!(local_state(root, &json!({"state_directory":".local/briareus-v1"})).is_ok());
}
#[test]
fn legacy_local_encryption_key_is_adopted_idempotently_without_rotation() {
    let (_dir, local) = fixture();
    fs::create_dir_all(&local.state).unwrap();
    let path = local.runtime();
    fs::write(&path, "CONTROL_PANEL_ENCRYPTION_KEY=original=protected\n").unwrap();
    ensure_owner_encryption_key(&path).unwrap();
    let initial = fs::read(&path).unwrap();
    ensure_owner_encryption_key(&path).unwrap();
    assert_eq!(initial, fs::read(&path).unwrap());
    let values = runtime_values(&path).unwrap();
    assert_eq!(values["BRIAREUS_ENCRYPTION_KEY"], "original=protected");
    assert_eq!(values["CONTROL_PANEL_ENCRYPTION_KEY"], "original=protected");
    fs::write(
        &path,
        "CONTROL_PANEL_ENCRYPTION_KEY=original=protected\nBRIAREUS_ENCRYPTION_KEY=changed\n",
    )
    .unwrap();
    assert!(ensure_owner_encryption_key(&path).is_err());
}

#[test]
fn initial_private_state_is_idempotent_and_does_not_replace_existing_tokens() {
    let (_dir, local) = fixture();
    write_test_routes(&local.root);
    local.init().unwrap();
    let path = local.runtime();
    let before = fs::read(&path).unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    local.init().unwrap();
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_initial_credentials(&local, &path);
}

fn write_test_routes(root: &Path) {
    fs::create_dir_all(root.join("tests/fixtures/zitadel")).unwrap();
    fs::write(
        root.join("tests/fixtures/zitadel/routes.yaml"),
        "host: auth.briareus.localhost\n",
    )
    .unwrap();
}

fn assert_initial_credentials(local: &Local<Fake>, path: &Path) {
    let values = runtime_values(path).unwrap();
    assert!(!values["BRIAREUS_SERVICE_TOKEN"].is_empty());
    assert!(!values["BRIAREUS_ENCRYPTION_KEY"].is_empty());
    assert!(!values.contains_key("CONTROL_PANEL_ENCRYPTION_KEY"));
    assert!(!values["POSTGRES_PASSWORD"].is_empty());
    assert!(
        fs::read_to_string(local.state.join("identity-routes.yaml"))
            .unwrap()
            .contains("auth.briareus.localhost")
    );
}

#[test]
fn known_previous_writer_blocks_start_without_running_new_containers() {
    let (dir, mut local) = fixture();
    local.config = json!({"previous_projects":["previous-application-owner"]});
    local.runner.active = true;
    let error = local
        .require_legacy_stack_stopped()
        .unwrap_err()
        .to_string();
    assert!(error.contains("previous-application-owner"));
    let calls = local.runner.calls.lock().unwrap();
    assert!(calls.iter().any(|(args, _)| {
        args.iter()
            .any(|p| p == "label=com.docker.compose.project=previous-application-owner")
    }));
    assert!(!calls.iter().any(|(args, _)| args.iter().any(|p| p == "up")));
    drop(dir);
}
#[test]
fn previous_services_are_checked_only_for_selected_owner() {
    let (_dir, mut local) = fixture();
    local.config = json!({"replaced_services":{
        "dependencies":[{"project":"existing-dependencies","service":"previous-mcp"}]
    }});
    local.runner.active = true;
    local
        .require_replaced_writers_stopped(&["control-panel-api".into()])
        .unwrap();
    assert!(local.runner.calls.lock().unwrap().is_empty());
    let error = local
        .require_replaced_writers_stopped(&["dependencies".into()])
        .unwrap_err()
        .to_string();
    assert!(error.contains("Stop the previous previous-mcp container"));
    assert!(local.runner.calls.lock().unwrap().iter().any(|(args, _)| {
        args.iter()
            .any(|p| p == "label=com.docker.compose.service=previous-mcp")
    }));
}
#[test]
fn isolated_compose_uses_independent_project_and_preserves_stop_path() {
    let (_dir, local) = fixture();
    fs::create_dir_all(&local.state).unwrap();
    fs::write(
        local.runtime(),
        "DEPLOYMENT_ENVIRONMENT=development\nCONTROL_PANEL_SERVICE_TOKEN=retired\n",
    )
    .unwrap();
    let service = LocalService::new(
        "control-panel-api",
        local
            .root
            .join("services/control-panel/api/docker-compose.yaml"),
    );
    let command = local.compose_command(&service).unwrap();
    assert!(command.contains(&"briareus-v1-development-control-panel-api".into()));
    assert_invalid_config_still_stops(&local, &service);
}

fn assert_invalid_config_still_stops(local: &Local<Fake>, service: &LocalService) {
    let before = local.runner.calls.lock().unwrap().len();
    assert!(
        local
            .compose_action(service, &["config", "--quiet"])
            .is_err()
    );
    assert_eq!(local.runner.calls.lock().unwrap().len(), before);
    local.compose_action(service, &["stop"]).unwrap();
    assert!(
        local
            .runner
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(args, _)| args.last().is_some_and(|a| a == "stop"))
    );
}
#[test]
fn actual_owned_compose_services_and_external_identity_fixture_are_discovered_without_docker() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let local = Local::open(root, Fake::default()).unwrap();
    let found = local.available().unwrap();
    let services = found.iter().filter(|x| !x.fixture).collect::<Vec<_>>();
    let count = owner_paths(&root.join("services")).unwrap().len();
    assert_eq!(services.len(), count);
    assert!(services.iter().any(|s| s.name == "waylane"));
    assert!(services.iter().any(|s| s.name == "chromium-provider"));
    assert!(services.iter().any(|s| s.name == "server"));
    assert!(services.iter().any(|s| s.name == "gateway"));
    assert!(found.iter().any(|s| s.name == "identity-test" && s.fixture));
    assert!(local.selected(&["unknown-owner".into()]).is_err());
    assert_eq!(local.selected(&[]).unwrap().len(), services.len());
}

#[test]
fn protected_home_preflight_uses_original_volume_and_network_none() {
    let (_dir, mut local) = fixture();
    fs::create_dir_all(&local.state).unwrap();
    fs::write(local.runtime(),"DEPLOYMENT_ENVIRONMENT=development\nBRIAREUS_LOCAL_WORKSPACE_VOLUME=existing-workspace\nBRIAREUS_LOCAL_TERMINAL_HOME_VOLUME=existing-home\n").unwrap();
    local.runner.volume_names = "existing-workspace\nexisting-home\n".into();
    let server = LocalService::new(
        "server",
        local.root.join("services/hands/server/docker-compose.yaml"),
    );
    local.prepare_local_server_home(&server).unwrap();
    let calls = local.runner.calls.lock().unwrap();
    assert_legacy_preflight_command(&calls);
    assert_home_preflight_guards();
}

fn assert_legacy_preflight_command(calls: &[CommandLog]) {
    assert!(calls.iter().any(|(args, _)| args.contains(
        &"type=volume,source=existing-workspace,target=/workspace,volume-nocopy".into()
    )));
    assert!(
        calls
            .iter()
            .any(|(args, _)| args.iter().any(|p| p == "--network")
                && args.last().is_some_and(|p| p == "legacy"))
    );
}

fn assert_home_preflight_guards() {
    assert!(HOME_PREFLIGHT.contains("Migrate the existing terminal-home volume"));
    assert!(HOME_PREFLIGHT.contains("Migrate the existing home/agent subpath"));
    assert!(HOME_PREFLIGHT.contains("/workspace/caches/server/data"));
}
