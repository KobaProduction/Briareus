//! Runtime environment checks, private state initialization and identity routes.
use super::*;
use base64::{Engine as _, engine::general_purpose::URL_SAFE};
use regex::Regex;
use std::{collections::BTreeMap, path::Component};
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
pub(super) fn local_state(root: &Path, config: &Value) -> Result<PathBuf> {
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
pub(super) fn ensure_owner_encryption_key(runtime: &Path) -> Result<()> {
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

pub(super) fn config_mapping(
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
        self.initialize_environment()?;
        self.identity_routes()?;
        self.report_initialized();
        Ok(())
    }

    fn initialize_environment(&self) -> Result<()> {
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
        ensure_owner_encryption_key(&runtime)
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
}
