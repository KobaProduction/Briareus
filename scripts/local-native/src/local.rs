//! Native V1 local stack orchestration. No automatic Docker mutation:
//! only explicit actions can create, build, stop or start local resources.
use crate::identity;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE};
use briareus_compose::{catalog, owner_paths};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};

const PROJECT_PREFIX: &str = "briareus-v1";
const RETIRED_KEYS: &[&str] = &[
    "CONTROL_PANEL_SERVICE_TOKEN",
    "CONTROL_PANEL_SESSION_SECRET",
    "OTEL_ENVIRONMENT",
    "OTLP_ENDPOINT",
    "OTLP_BEARER_TOKEN",
    "ZITADEL_ISSUER_URL",
    "MCP_PUBLIC_BASE_URL",
    "MCP_ALLOWED_HOSTS",
    "MCP_ALLOWED_ORIGINS",
    "CONTROL_PANEL_PUBLIC_BASE_URL",
    "OIDC_ROLES_CLAIM_PATH",
    "OIDC_ROLES_FORMAT",
];
const ALLOWED_ENVIRONMENTS: &[&str] = &["development", "production", "staging", "test"];

pub trait Runner {
    fn run(&self, args: &[String], additions: &[(&str, &str)]) -> Result<()>;
    fn output(&self, args: &[String]) -> Result<String>;
    fn success(&self, args: &[String]) -> Result<bool>;
}
pub struct HostRunner {
    root: PathBuf,
}
impl HostRunner {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
    }
    fn command(&self, args: &[String]) -> Result<Command> {
        let (program, rest) = args.split_first().context("Empty local command")?;
        let mut cmd = Command::new(program);
        cmd.current_dir(&self.root).args(rest);
        Ok(cmd)
    }
}
impl Runner for HostRunner {
    fn run(&self, args: &[String], additions: &[(&str, &str)]) -> Result<()> {
        let mut command = self.command(args)?;
        for (key, value) in additions {
            command.env(key, value);
        }
        let status = command.status()?;
        ensure!(status.success(), "Local command failed (status {status})");
        Ok(())
    }
    fn output(&self, args: &[String]) -> Result<String> {
        let output = self.command(args)?.output()?;
        ensure!(output.status.success(), "Local diagnostic command failed");
        Ok(String::from_utf8(output.stdout)?)
    }
    fn success(&self, args: &[String]) -> Result<bool> {
        Ok(self
            .command(args)?
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
            .success())
    }
}
fn args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).into()).collect()
}
#[derive(Clone, Debug)]
pub struct LocalService {
    pub name: String,
    pub compose: PathBuf,
    pub fixture: bool,
}
impl LocalService {
    pub fn new(name: &str, compose: PathBuf) -> Self {
        Self {
            name: name.into(),
            compose,
            fixture: false,
        }
    }
}
pub struct Local<R: Runner> {
    pub root: PathBuf,
    pub state: PathBuf,
    pub config: Value,
    pub runner: R,
}
fn safe_relative(value: &str) -> Result<&Path> {
    let path = Path::new(value);
    ensure!(
        !path.is_absolute(),
        "Local state must remain inside ignored .local"
    );
    ensure!(
        path.components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
        "Local state must remain inside ignored .local"
    );
    Ok(path)
}
fn local_state(root: &Path, config: &Value) -> Result<PathBuf> {
    let source = config["state_directory"]
        .as_str()
        .unwrap_or(".local/briareus-v1");
    let relative = safe_relative(source)?;
    let path = root.join(relative);
    ensure!(
        path.starts_with(root.join(".local")) && path != root.join(".local"),
        "Local state must remain inside ignored .local"
    );
    require_private_ancestors(root, relative)?;
    Ok(path)
}

fn require_private_ancestors(root: &Path, relative: &Path) -> Result<()> {
    // Reject a symlink along any pre-existing ancestor of local private state.
    let mut current = root.to_path_buf();
    for piece in relative.components() {
        if let Component::Normal(part) = piece {
            current.push(part);
            if let Ok(meta) = fs::symlink_metadata(&current) {
                ensure!(
                    !meta.file_type().is_symlink(),
                    "Local state must not follow symlinks"
                );
            }
        }
    }
    Ok(())
}
fn local_configuration(root: &Path) -> Result<Value> {
    let path = root.join(".local/briareus-development.json");
    if !path.exists() {
        return Ok(json!({}));
    }
    ensure!(
        !fs::symlink_metadata(&path)?.file_type().is_symlink(),
        "Local configuration must not be a symlink"
    );
    let source: Value = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(source.is_object(), "Invalid local Briareus configuration");
    Ok(source)
}

pub fn runtime_values(runtime: &Path) -> Result<BTreeMap<String, String>> {
    ensure!(
        !fs::symlink_metadata(runtime)?.file_type().is_symlink(),
        "Local configuration file must not be a symlink"
    );
    let text = fs::read_to_string(runtime)
        .with_context(|| format!("Missing local state {}", runtime.display()))?;
    let mut values = BTreeMap::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            values.insert(key.to_string(), value.to_string());
        }
    }
    Ok(values)
}

pub fn validate_inputs(runtime: &Path) -> Result<BTreeMap<String, String>> {
    let values = runtime_values(runtime)?;
    let retired: Vec<_> = RETIRED_KEYS
        .iter()
        .filter(|key| values.contains_key(**key))
        .collect();
    ensure!(
        retired.is_empty(),
        "Retired local environment keys: {}; configure canonical keys explicitly before continuing",
        retired.into_iter().copied().collect::<Vec<_>>().join(", ")
    );
    Ok(values)
}
fn append_missing(runtime: &Path, additions: &BTreeMap<String, String>) -> Result<()> {
    let old = fs::read_to_string(runtime)?;
    let mut additional = String::new();
    if !old.is_empty() && !old.ends_with('\n') {
        additional.push('\n');
    }
    let original = runtime_values(runtime)?;
    for (name, value) in additions {
        if !original.contains_key(name) {
            additional.push_str(&format!("{name}={value}\n"));
        }
    }
    append_values(runtime, &additional)
}

fn append_values(runtime: &Path, additional: &str) -> Result<()> {
    if !additional.trim().is_empty() {
        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(runtime)?
            .write_all(additional.as_bytes())?;
    }
    Ok(())
}
pub fn ensure_deployment_environment(runtime: &Path) -> Result<()> {
    let values = validate_inputs(runtime)?;
    let environment = values
        .get("DEPLOYMENT_ENVIRONMENT")
        .map(String::as_str)
        .unwrap_or("development");
    ensure!(
        ALLOWED_ENVIRONMENTS.contains(&environment),
        "Invalid DEPLOYMENT_ENVIRONMENT; configuration was not rewritten"
    );
    append_missing(
        runtime,
        &BTreeMap::from([
            ("DEPLOYMENT_ENVIRONMENT".into(), "development".into()),
            ("OTEL_NAMESPACE".into(), "briareus".into()),
        ]),
    )
}
pub fn ensure_dependency_environment(runtime: &Path) -> Result<()> {
    let values = validate_inputs(runtime)?;
    let mut missing = BTreeMap::new();
    for (key, default) in [
        ("POSTGRES_USERNAME", Some("postgres")),
        ("POSTGRES_DATABASE", Some("briareus")),
        ("POSTGRES_PASSWORD", None),
        ("VALKEY_USERNAME", Some("default")),
        ("VALKEY_PASSWORD", None),
    ] {
        if !values.contains_key(key) {
            let value = match default {
                Some(value) => value.to_string(),
                None => identity::token(48)?,
            };
            missing.insert(key.into(), value);
        }
    }
    append_missing(runtime, &missing)
}
/// Preserve the existing Fernet key when updating local V1 environments.
/// Never invent a second key or silently change credentials already at rest.
fn ensure_owner_encryption_key(runtime: &Path) -> Result<()> {
    let values = validate_inputs(runtime)?;
    let current = values.get("BRIAREUS_ENCRYPTION_KEY");
    let legacy = values.get("CONTROL_PANEL_ENCRYPTION_KEY");
    match (current, legacy) {
        (Some(current), Some(legacy)) => {
            ensure!(
                !current.is_empty() && current == legacy,
                "Local encryption key names have different values; refuse implicit rotation"
            );
        }
        (Some(current), None) => ensure!(!current.is_empty(), "Local encryption key is empty"),
        (None, Some(legacy)) => migrate_owner_encryption_key(runtime, legacy)?,
        (None, None) => bail!("Missing local BRIAREUS_ENCRYPTION_KEY"),
    }
    Ok(())
}

fn migrate_owner_encryption_key(runtime: &Path, legacy: &str) -> Result<()> {
    ensure!(!legacy.is_empty(), "Legacy local encryption key is empty");
    append_missing(
        runtime,
        &BTreeMap::from([("BRIAREUS_ENCRYPTION_KEY".into(), legacy.into())]),
    )
}

pub fn preserve_configuration(runtime: &Path, config: &Value, state: &Path) -> Result<()> {
    ensure!(
        config.get("environment_aliases").is_none(),
        "Remove retired environment_aliases; configure canonical keys explicitly"
    );
    let values = preserved_values(config, state)?;
    validate_inputs(runtime)?;
    append_missing(runtime, &values)
}

fn preserved_values(config: &Value, state: &Path) -> Result<BTreeMap<String, String>> {
    let environment = config_mapping(
        config,
        "environment_overrides",
        "Invalid local environment overrides",
    )?;
    let overrides = config_mapping(
        config,
        "volume_overrides",
        "Invalid local volume configuration",
    )?;
    let mut values = BTreeMap::from([(
        "BRIAREUS_LOCAL_STATE_DIR".into(),
        state.display().to_string(),
    )]);
    for part in [overrides, environment] {
        add_overrides(&mut values, &part)?;
    }
    Ok(values)
}

fn config_mapping(
    config: &Value,
    key: &str,
    error: &'static str,
) -> Result<serde_json::Map<String, Value>> {
    match config.get(key) {
        Some(value) => value.as_object().cloned().context(error),
        None => Ok(serde_json::Map::new()),
    }
}

fn add_overrides(
    values: &mut BTreeMap<String, String>,
    overrides: &serde_json::Map<String, Value>,
) -> Result<()> {
    for (name, value) in overrides {
        let text = value.as_str().context("Invalid local volume identity")?;
        ensure!(
            !RETIRED_KEYS.contains(&name.as_str()),
            "Retired local environment override: {name}"
        );
        values.insert(name.clone(), text.to_string());
    }
    Ok(())
}

pub fn compose_environment(runtime: &Path) -> Result<String> {
    let values = runtime_values(runtime)?;
    let env = std::env::var("DEPLOYMENT_ENVIRONMENT")
        .ok()
        .or_else(|| values.get("DEPLOYMENT_ENVIRONMENT").cloned())
        .unwrap_or_default();
    ensure!(
        ALLOWED_ENVIRONMENTS.contains(&env.as_str()),
        "DEPLOYMENT_ENVIRONMENT must be development, production, staging or test"
    );
    Ok(env)
}
impl<R: Runner> Local<R> {
    pub fn open(root: &Path, runner: R) -> Result<Self> {
        let root = root.canonicalize()?;
        let config = local_configuration(&root)?;
        let state = local_state(&root, &config)?;
        Ok(Self {
            root,
            config,
            state,
            runner,
        })
    }
    pub fn runtime(&self) -> PathBuf {
        self.state.join("runtime.env")
    }

    pub fn init(&self) -> Result<()> {
        fs::create_dir_all(self.state.join("secrets"))?;
        fs::create_dir_all(self.state.join("zitadel-bootstrap"))?;
        let runtime = self.runtime();
        if !runtime.exists() {
            self.write_initial_runtime(&runtime)?;
        }
        if self.state.join("identity.env").is_file() {
            validate_inputs(&self.state.join("identity.env"))?;
        }
        preserve_configuration(&runtime, &self.config, &self.state)?;
        ensure_deployment_environment(&runtime)?;
        ensure_dependency_environment(&runtime)?;
        ensure_owner_encryption_key(&runtime)?;
        self.identity_routes()?;
        self.report_initialized();
        Ok(())
    }

    fn report_initialized(&self) {
        println!(
            "Local state ready: {}; existing credentials preserved.",
            self.state.display()
        );
    }

    fn write_initial_runtime(&self, runtime: &Path) -> Result<()> {
        let values = self.initial_runtime_values()?;
        let body = values
            .into_iter()
            .map(|(key, value)| format!("{key}={value}\n"))
            .collect::<String>();
        identity::write_private(runtime, body.as_bytes())
    }

    fn initial_runtime_values(&self) -> Result<[(&'static str, String); 9]> {
        let encoded = URL_SAFE.encode(identity::secure_random(32)?);
        Ok([
            ("BRIAREUS_LOCAL_STATE_DIR", self.state.display().to_string()),
            ("BRIAREUS_SERVICE_TOKEN", identity::token(48)?),
            ("BRIAREUS_ENCRYPTION_KEY", encoded),
            ("BROWSER_CONTROL_TOKEN", identity::token(48)?),
            ("ZITADEL_MASTERKEY", identity::hex_secret(16)?),
            ("ZITADEL_POSTGRES_PASSWORD", identity::token(48)?),
            ("ZITADEL_SESSION_COOKIE_SECRET", identity::hex_secret(16)?),
            ("SERVICE_URL_GATEWAY", "http://localhost:18080".into()),
            ("TZ", "Europe/Moscow".into()),
        ])
    }

    fn identity_routes(&self) -> Result<()> {
        let values = runtime_values(&self.runtime())?;
        let host = values
            .get("BRIAREUS_LOCAL_IDENTITY_HOST")
            .map(String::as_str)
            .unwrap_or("auth.briareus.localhost");
        ensure!(
            host.ends_with(".localhost") && Regex::new(r"^[A-Za-z0-9.-]+$")?.is_match(host),
            "Local identity host must be a localhost subdomain"
        );
        let template = fs::read_to_string(self.root.join("tests/fixtures/zitadel/routes.yaml"))?;
        identity::write_private(
            &self.state.join("identity-routes.yaml"),
            template.replace("auth.briareus.localhost", host).as_bytes(),
        )
    }

    pub fn available(&self) -> Result<Vec<LocalService>> {
        let mut services = catalog::services(&self.root)?
            .into_iter()
            .map(|item| LocalService::new(&item.name, self.root.join(item.directory)))
            .collect::<Vec<_>>();
        for compose in owner_paths(&self.root.join("tests/fixtures"))? {
            let dir = compose.parent().context("Missing fixture owner")?;
            let name = if dir.file_name().is_some_and(|s| s == "zitadel") {
                "identity-test".into()
            } else {
                dir.file_name().unwrap().to_string_lossy().to_string()
            };
            services.push(LocalService {
                name,
                compose,
                fixture: true,
            });
        }
        Ok(services)
    }
    pub fn selected(&self, names: &[String]) -> Result<Vec<LocalService>> {
        let available = self.available()?;
        validate_selection(names, &available)?;
        Ok(available
            .into_iter()
            .filter(|s| names.is_empty() && !s.fixture || names.contains(&s.name))
            .collect())
    }

    pub fn compose_command(&self, service: &LocalService) -> Result<Vec<String>> {
        let env = compose_environment(&self.runtime())?;
        ensure!(
            env == "development",
            "The local launcher preserves development volumes; use generic Compose elsewhere"
        );
        let project = format!("{PROJECT_PREFIX}-{env}-{}", service.name);
        let mut parts = args(&["docker", "compose", "--project-name", &project]);
        append_path_argument(&mut parts, "--env-file", &self.runtime());
        let identity = self.state.join("identity.env");
        if identity.is_file() {
            append_path_argument(&mut parts, "--env-file", &identity);
        }
        append_path_argument(&mut parts, "--file", &service.compose);
        let local = service.compose.with_file_name("docker-compose.local.yaml");
        if !service.fixture && local.is_file() {
            append_path_argument(&mut parts, "--file", &local);
        }
        Ok(parts)
    }
    pub fn compose_action(&self, service: &LocalService, argv: &[&str]) -> Result<()> {
        ensure!(!argv.is_empty(), "Missing Docker Compose action");
        if argv[0] != "stop" {
            self.validate_runtime_paths()?;
        }
        let mut command = self.compose_command(service)?;
        command.extend(argv.iter().map(|s| (*s).to_string()));
        if service.name == "gateway" && argv[0] != "stop" {
            self.run_gateway_command(&command)
        } else {
            self.runner.run(&command, &[])
        }
    }

    fn validate_runtime_paths(&self) -> Result<()> {
        for path in [self.runtime(), self.state.join("identity.env")] {
            if path.is_file() {
                validate_inputs(&path)?;
            }
        }
        Ok(())
    }

    fn run_gateway_command(&self, command: &[String]) -> Result<()> {
        let pat = self.state.join("zitadel-bootstrap/admin.pat");
        ensure!(
            pat.is_file(),
            "Start isolated identity fixture before Gateway"
        );
        let token = fs::read_to_string(pat)?;
        self.runner
            .run(command, &[("OIDC_PROVISIONING_TOKEN", token.trim())])
    }
    fn check_docker_active(&self, filters: &[String]) -> Result<bool> {
        let mut cmd = args(&["docker", "ps"]);
        for filter in filters {
            cmd.push("--filter".into());
            cmd.push(filter.clone());
        }
        cmd.push("--quiet".into());
        Ok(!self.runner.output(&cmd)?.trim().is_empty())
    }
    pub fn require_legacy_stack_stopped(&self) -> Result<()> {
        let previous = self
            .config
            .get("previous_projects")
            .cloned()
            .unwrap_or_else(|| json!(["briareus-v1-local"]));
        let projects = previous
            .as_array()
            .context("Invalid previous local project identities")?;
        for entry in projects {
            let project = entry
                .as_str()
                .context("Invalid previous local project identities")?;
            if self.check_docker_active(&[format!("label=com.docker.compose.project={project}")])? {
                bail!("Stop the old {project} stack before starting replacement owners");
            }
        }
        Ok(())
    }
    pub fn require_replaced_writers_stopped(&self, names: &[String]) -> Result<()> {
        let projects = config_mapping(
            &self.config,
            "replaced_projects",
            "Invalid local replacement projects",
        )?;
        let services = config_mapping(
            &self.config,
            "replaced_services",
            "Invalid local replacement services",
        )?;
        for name in names {
            let previous = projects.get(name).cloned().unwrap_or_else(|| json!([]));
            self.require_previous_projects_stopped(name, &previous)?;
            let previous = services.get(name).cloned().unwrap_or_else(|| json!([]));
            self.require_previous_services_stopped(name, &previous)?;
        }
        Ok(())
    }

    fn require_previous_projects_stopped(&self, name: &str, previous: &Value) -> Result<()> {
        for item in previous
            .as_array()
            .context("Invalid local replacement project identities")?
        {
            let project = item
                .as_str()
                .context("Invalid local replacement project identities")?;
            if self.check_docker_active(&[format!("label=com.docker.compose.project={project}")])? {
                bail!("Stop {project} before starting replacement {name} owner");
            }
        }
        Ok(())
    }

    fn require_previous_services_stopped(&self, name: &str, previous: &Value) -> Result<()> {
        for item in previous
            .as_array()
            .context("Invalid previous service identities")?
        {
            let project = previous_identity(&item["project"])?;
            let service = previous_identity(&item["service"])?;
            if self.check_docker_active(&[
                format!("label=com.docker.compose.project={project}"),
                format!("label=com.docker.compose.service={service}"),
            ])? {
                bail!(
                    "Stop the previous {service} container before starting its replacement in {name}"
                );
            }
        }
        Ok(())
    }

    fn networks(&self) -> Result<()> {
        let env = compose_environment(&self.runtime())?;
        let name = format!("{PROJECT_PREFIX}-{env}-private");
        if !self
            .runner
            .success(&args(&["docker", "network", "inspect", &name]))?
        {
            self.create_network(&name, &env)?;
        }
        Ok(())
    }

    fn create_network(&self, name: &str, env: &str) -> Result<()> {
        self.runner.run(
            &args(&[
                "docker",
                "network",
                "create",
                "--label",
                "briareus.version=1",
                "--label",
                &format!("deployment.environment={env}"),
                name,
            ]),
            &[],
        )
    }

    pub fn bootstrap_identity(&self) -> Result<()> {
        let identity = self.state.join("identity.env");
        let issuer = if identity.is_file() {
            validate_inputs(&identity)?
                .get("OIDC_ISSUER_URL")
                .cloned()
                .context("Existing identity configuration requires OIDC_ISSUER_URL")?
        } else {
            "http://auth.briareus.localhost:18081".into()
        };
        identity::bootstrap(&self.state, &issuer, "http://localhost:18080")
    }
    pub fn start_dependencies(&self) -> Result<()> {
        self.init()?;
        self.require_legacy_stack_stopped()?;
        self.require_replaced_writers_stopped(&["dependencies".to_string()])?;
        self.networks()?;
        for service in self.selected(&["dependencies".into()])? {
            self.compose_action(&service, &["up", "-d", "--wait", "--wait-timeout", "300"])?;
        }
        Ok(())
    }
    pub fn start_identity_fixture(&self) -> Result<()> {
        self.init()?;
        self.require_legacy_stack_stopped()?;
        for service in self.selected(&["identity-test".into()])? {
            self.compose_action(&service, &["up", "-d", "--wait", "--wait-timeout", "300"])?;
        }
        Ok(())
    }
    pub fn build(&self, names: &[String]) -> Result<()> {
        self.init()?;
        for service in self.selected(names)? {
            if !service.fixture {
                self.compose_action(&service, &["build"])?;
            }
        }
        Ok(())
    }
    pub fn start(&self, names: &[String]) -> Result<()> {
        self.require_legacy_stack_stopped()?;
        let mut services = self.selected(names)?;
        self.require_replaced_writers_stopped(
            &services.iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
        )?;
        self.networks()?;
        services.sort_by_key(|s| match s.name.as_str() {
            "dependencies" => 0,
            "gateway" => 1,
            "control-panel-api" => 2,
            _ => 3,
        });
        for service in services {
            self.start_service(&service)?;
        }
        Ok(())
    }

    fn start_service(&self, service: &LocalService) -> Result<()> {
        if service.name == "server" {
            self.prepare_local_server_home(service)?;
        }
        let timeout = if service.name == "dependencies" || service.fixture {
            "300"
        } else {
            "180"
        };
        self.compose_action(service, &["up", "-d", "--wait", "--wait-timeout", timeout])
    }

    pub fn stop(&self, names: &[String]) -> Result<()> {
        for service in self.selected(names)? {
            self.compose_action(&service, &["stop"])?;
        }
        Ok(())
    }
    pub fn validate(&self, names: &[String]) -> Result<()> {
        for service in self.selected(names)? {
            self.compose_action(&service, &["config", "--quiet"])?;
        }
        Ok(())
    }
    pub fn status(&self) -> Result<()> {
        let env = compose_environment(&self.runtime())?;
        for service in self.available()? {
            self.status_for(&format!("{PROJECT_PREFIX}-{env}-{}", service.name))?;
        }
        println!(
            "Dependencies are one deployment with three containers. ZITADEL is external; identity-test is an optional isolated test fixture outside the Briareus network."
        );
        Ok(())
    }

    fn status_for(&self, name: &str) -> Result<()> {
        self.runner.run(
            &args(&[
                "docker",
                "ps",
                "-a",
                "--filter",
                &format!("label=com.docker.compose.project={name}"),
                "--format",
                "{{.Names}}\t{{.Status}}",
            ]),
            &[],
        )
    }

    fn home_volume_names(&self) -> Result<(String, String)> {
        let values = runtime_values(&self.runtime())?;
        let workspace = std::env::var("BRIAREUS_LOCAL_WORKSPACE_VOLUME")
            .ok()
            .or_else(|| values.get("BRIAREUS_LOCAL_WORKSPACE_VOLUME").cloned())
            .unwrap_or_else(|| "briareus-v1-local-workspace".into());
        let legacy = std::env::var("BRIAREUS_LOCAL_TERMINAL_HOME_VOLUME")
            .ok()
            .or_else(|| values.get("BRIAREUS_LOCAL_TERMINAL_HOME_VOLUME").cloned())
            .unwrap_or_else(|| "briareus-v1-local-terminal-home".into());
        let valid = Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]*$")?;
        ensure!(
            valid.is_match(&workspace) && valid.is_match(&legacy),
            "Invalid local workspace or legacy home volume name"
        );
        Ok((workspace, legacy))
    }

    pub fn prepare_local_server_home(&self, service: &LocalService) -> Result<()> {
        let (workspace, legacy) = self.home_volume_names()?;
        let volumes =
            self.runner
                .output(&args(&["docker", "volume", "ls", "--format", "{{.Name}}"]))?;
        let names = volumes.lines().collect::<BTreeSet<_>>();
        ensure!(
            names.contains(workspace.as_str()),
            "Start local Dependencies to create the workspace volume first"
        );
        self.ensure_local_server_image(service)?;
        let mode = if names.contains(legacy.as_str()) {
            "legacy"
        } else {
            "fresh"
        };
        self.runner.run(&home_preflight_args(&workspace, mode), &[])
    }

    fn ensure_local_server_image(&self, service: &LocalService) -> Result<()> {
        if !self
            .runner
            .success(&args(&["docker", "image", "inspect", LOCAL_SERVER_IMAGE]))?
        {
            self.compose_action(service, &["build"])?;
        }
        Ok(())
    }
}

const LOCAL_SERVER_IMAGE: &str = "briareus-v1-server:local";

fn home_preflight_args(workspace: &str, mode: &str) -> Vec<String> {
    args(&[
        "docker",
        "run",
        "--rm",
        "--network",
        "none",
        "--user",
        "0:0",
        "--mount",
        &format!("type=volume,source={workspace},target=/workspace,volume-nocopy"),
        "--entrypoint",
        "/bin/sh",
        LOCAL_SERVER_IMAGE,
        "-ec",
        HOME_PREFLIGHT,
        "home-preflight",
        mode,
    ])
}

fn previous_identity(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|x| !x.is_empty())
        .context("Invalid previous service identity")
}

fn append_path_argument(parts: &mut Vec<String>, option: &str, path: &Path) {
    parts.push(option.into());
    parts.push(path.display().to_string());
}

fn validate_selection(names: &[String], available: &[LocalService]) -> Result<()> {
    let known: BTreeSet<_> = available.iter().map(|x| x.name.as_str()).collect();
    let missing: BTreeSet<_> = names
        .iter()
        .filter(|s| !known.contains(s.as_str()))
        .collect();
    ensure!(
        missing.is_empty(),
        "Unknown services: {}",
        missing
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(())
}

// This command is the same in-container filesystem preflight previously run by the
// Python launcher. It executes only in an explicitly requested local Server start.
const HOME_PREFLIGHT: &str = r#"
set -eu
if [ -e /workspace/home ] || [ -L /workspace/home ]; then
    echo 'Migrate the existing home/agent subpath to .state/server before starting Server' >&2
    exit 1
fi
if [ ! -e /workspace/.state/server ] && [ ! -L /workspace/.state/server ]; then
    if [ "$1" = legacy ]; then
        echo 'Migrate the existing terminal-home volume before starting Server' >&2
        exit 1
    fi
    chown 0:0 /workspace
    chmod 1777 /workspace
    [ ! -L /workspace/.state ]
    if [ ! -e /workspace/.state ]; then
        install -d -o 0 -g 0 -m 0700 /workspace/.state
    fi
    [ "$(stat -c '%u:%g:%a' /workspace/.state)" = 0:0:700 ]
    install -d -o 1000 -g 1000 -m 0700 /workspace/.state/server
fi
[ ! -L /workspace/.state ] && [ ! -L /workspace/.state/server ]
[ -d /workspace/.state ] && [ -d /workspace/.state/server ]
[ "$(stat -c '%u:%a' /workspace)" = 0:1777 ]
[ "$(stat -c '%u:%g:%a' /workspace/.state)" = 0:0:700 ]
[ "$(stat -c '%u:%g:%a' /workspace/.state/server)" = 1000:1000:700 ]
if [ "$1" = legacy ] &&
    [ -z "$(find /workspace/.state/server -mindepth 1 -maxdepth 1 -print -quit)" ]; then
    echo 'Existing terminal-home volume requires migration, not an empty home' >&2
    exit 1
fi
[ ! -L /workspace/caches ]
if [ ! -d /workspace/caches ]; then
    install -d -o 0 -g 0 -m 0755 /workspace/caches
fi
[ "$(stat -c '%u:%g:%a' /workspace/caches)" = 0:0:755 ]
[ ! -L /workspace/caches/server ] && [ ! -L /workspace/caches/server/data ]
if [ ! -e /workspace/caches/server ]; then
    install -d -o 0 -g 0 -m 0700 /workspace/caches/server
    install -d -o 1000 -g 1000 -m 0700 /workspace/caches/server/data
fi
[ -d /workspace/caches/server ] && [ -d /workspace/caches/server/data ]
case "$(stat -c '%u:%g:%a' /workspace/caches/server)" in
    0:0:700|0:41001:710) ;;
    *) echo 'Unexpected Server cache parent ownership' >&2; exit 1 ;;
esac
[ "$(stat -c '%u:%g:%a' /workspace/caches/server/data)" = 1000:1000:700 ]
"#;

#[cfg(test)]
mod tests {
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
        assert_eq!(services.len(), 19);
        assert!(services.iter().any(|s| s.name == "chromium-provider"));
        assert!(services.iter().any(|s| s.name == "server"));
        assert!(services.iter().any(|s| s.name == "gateway"));
        assert!(found.iter().any(|s| s.name == "identity-test" && s.fixture));
        assert!(local.selected(&["unknown-owner".into()]).is_err());
        assert_eq!(local.selected(&[]).unwrap().len(), 19);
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
}
