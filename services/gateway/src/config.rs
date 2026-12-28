//! Launch admission for the three deployment boundaries. Public release is an
//! explicit image command, not an operator-controlled authentication switch.
use crate::domain::PublicOrigin;
use briareus_oidc_verifier_rs::{MachineCredential, OidcSettings, RolesFormat};
use briareus_service_discovery_rs::{DiscoveryConfig, ServiceIdentity};
use std::{collections::BTreeMap, env, net::IpAddr};
use url::Url;

mod launch;
#[cfg(test)]
mod tests;
#[cfg(test)]
use launch::{RequestedMode, configured_mode, external_https, requested_mode};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayMode {
    Test,
    LocalContainer,
    Public,
}

fn flag(name: &str, read: &impl Fn(&str) -> Option<String>) -> anyhow::Result<bool> {
    match read(name).as_deref() {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        _ => anyhow::bail!("Invalid {name} mode flag"),
    }
}

fn required_with(name: &str, read: &impl Fn(&str) -> Option<String>) -> anyhow::Result<String> {
    let value = read(name).ok_or_else(|| anyhow::anyhow!("{name} is required"))?;
    anyhow::ensure!(
        !value.trim().is_empty() && value.trim() == value,
        "{name} must be configured"
    );
    Ok(value)
}

fn optional_with(
    name: &str,
    read: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<Option<String>> {
    read(name)
        .map(|value| {
            anyhow::ensure!(
                !value.trim().is_empty() && value.trim() == value,
                "{name} must be configured"
            );
            Ok(value)
        })
        .transpose()
}

pub struct RuntimeConfig {
    pub mode: GatewayMode,
    pub ip: IpAddr,
    pub port: u16,
    pub node: String,
    pub api: Option<String>,
    pub ui: Option<String>,
}

// Only this module reads process configuration. Credentials are not Debug/Serialize.
pub(crate) enum VerificationStrategy {
    Jwt,
    Introspection(MachineCredential),
}
pub(crate) struct IdentityConfig {
    pub settings: OidcSettings,
    pub origin: PublicOrigin,
    pub strategy: VerificationStrategy,
}
pub(crate) struct DirectoryConfig {
    pub environment: String,
    pub discovery: Option<DiscoveryConfig>,
    pub targets: BTreeMap<String, Url>,
}
pub(crate) struct PrivateIdentityConfig {
    pub service_token: String,
    pub browser_client_id: String,
}
pub(crate) struct DetailCaptureConfig {
    pub node: String,
    pub selection: Option<String>,
}

pub(crate) struct ClickHouseConfig {
    pub url: String,
    pub user: String,
    pub password: String,
    pub node: String,
}

fn clickhouse_config(
    node: &str,
    read: &impl Fn(&str) -> Option<String>,
) -> Option<ClickHouseConfig> {
    read("CLICKHOUSE_PASSWORD")
        .filter(|password| !password.is_empty())
        .map(|password| ClickHouseConfig {
            url: "http://clickhouse:8123".into(),
            user: "briareus_mcp".into(),
            password,
            node: node.into(),
        })
}

pub(crate) struct GatewayConfig {
    pub runtime: RuntimeConfig,
    pub identity: Option<IdentityConfig>,
    pub directory: DirectoryConfig,
    pub private_identity: Option<PrivateIdentityConfig>,
    pub provisioning_token: Option<String>,
    pub websocket_max_bytes: usize,
    pub audit_root: std::path::PathBuf,
    pub clickhouse: Option<ClickHouseConfig>,
    pub detail_capture: DetailCaptureConfig,
    pub commit: String,
    pub telemetry: briareus_telemetry::TelemetryConfig,
}

fn build_detail_capture(
    node: &str,
    enabled: bool,
    read: &impl Fn(&str) -> Option<String>,
) -> DetailCaptureConfig {
    DetailCaptureConfig {
        node: node.into(),
        selection: read("GATEWAY_MCP_DETAIL_CAPTURE")
            .filter(|s| !s.is_empty())
            .or_else(|| enabled.then(|| "history".into())),
    }
}

fn source_commit(read: impl Fn(&str) -> Option<String>) -> String {
    read("SOURCE_COMMIT")
        .filter(|value| !value.trim().is_empty())
        .or_else(|| read("BUILD_SHA").filter(|value| !value.trim().is_empty()))
        .unwrap_or_else(|| "unknown".into())
}

fn deployment_value(
    mode: GatewayMode,
    name: &str,
    read: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<Option<String>> {
    if mode == GatewayMode::Test {
        Ok(read(name))
    } else {
        Ok(Some(required_with(name, read)?))
    }
}

fn roles_for(organization: &str, audience: &str) -> (RolesFormat, Vec<String>) {
    if organization.is_empty() {
        (RolesFormat::List, vec!["roles".into()])
    } else {
        (
            RolesFormat::OrganizationGrants,
            vec![format!("urn:zitadel:iam:org:project:{audience}:roles")],
        )
    }
}

fn verification_strategy(
    issuer: &str,
    read: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<VerificationStrategy> {
    match read("OIDC_TOKEN_VERIFICATION").as_deref().unwrap_or("jwt") {
        "jwt" => Ok(VerificationStrategy::Jwt),
        "introspection" => Ok(VerificationStrategy::Introspection(
            MachineCredential::from_application_json(
                &required_with("MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL", read)?,
                issuer,
            )?,
        )),
        _ => anyhow::bail!("Unsupported OIDC_TOKEN_VERIFICATION"),
    }
}

fn oidc_settings(
    issuer: String,
    node: &str,
    read: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<OidcSettings> {
    let audience = required_with("OIDC_AUDIENCE", read)?;
    let organization = read("OIDC_ROLES_ORGANIZATION_ID").unwrap_or_default();
    let (roles_format, roles_claim_path) = roles_for(&organization, &audience);
    let algorithms = read("OIDC_JWT_ALGORITHMS")
        .unwrap_or_else(|| "RS256".into())
        .split(',')
        .map(|value| value.trim().to_owned())
        .collect();
    Ok(OidcSettings {
        issuer,
        audience,
        required_role: node.to_owned(),
        roles_claim_path,
        roles_format,
        roles_organization_id: organization,
        algorithms,
    })
}

impl IdentityConfig {
    fn from_input(
        mode: GatewayMode,
        node: &str,
        read: &impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Option<Self>> {
        let Some(issuer) = deployment_value(mode, "OIDC_ISSUER_URL", read)? else {
            return Ok(None);
        };
        let settings = oidc_settings(issuer.clone(), node, read)?;
        let origin = PublicOrigin::parse(&required_with("SERVICE_URL_GATEWAY", read)?)?;
        let strategy = verification_strategy(&issuer, read)?;
        Ok(Some(Self {
            settings,
            origin,
            strategy,
        }))
    }
}

fn valkey_url(mode: GatewayMode, read: &impl Fn(&str) -> Option<String>) -> anyhow::Result<String> {
    if mode == GatewayMode::Public {
        required_with("VALKEY_URL", read)
    } else {
        Ok(read("VALKEY_URL").unwrap_or_else(|| "redis://valkey:6379/0".into()))
    }
}

fn discovery_config(
    mode: GatewayMode,
    environment: &str,
    read: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<Option<DiscoveryConfig>> {
    let password = deployment_value(mode, "VALKEY_PASSWORD", read)?.unwrap_or_default();
    let valkey_url = valkey_url(mode, read)?;
    Ok((!password.is_empty()).then(|| DiscoveryConfig {
        enabled: true,
        valkey_url,
        username: read("VALKEY_USERNAME").unwrap_or_else(|| "default".into()),
        password,
        namespace: read("VALKEY_NAMESPACE").unwrap_or_else(|| "briareus:v1".into()),
        environment: environment.to_owned(),
    }))
}

fn test_target_origin(raw: &str) -> anyhow::Result<Url> {
    let url = Url::parse(raw).map_err(|_| anyhow::anyhow!("Invalid test target origin"))?;
    anyhow::ensure!(
        url.scheme() == "http"
            && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none(),
        "Test service targets must be local HTTP origins"
    );
    Ok(url)
}

fn test_targets(read: &impl Fn(&str) -> Option<String>) -> anyhow::Result<BTreeMap<String, Url>> {
    let Some(value) = read("GATEWAY_TEST_TARGETS_JSON") else {
        return Ok(BTreeMap::new());
    };
    let supplied: BTreeMap<String, String> =
        serde_json::from_str(&value).map_err(|_| anyhow::anyhow!("Invalid test target map"))?;
    anyhow::ensure!(supplied.len() <= 25, "Too many test service targets");
    let mut targets = BTreeMap::new();
    for (key, value) in supplied {
        ServiceIdentity::new(&key, "Fixture", "svc")?;
        targets.insert(key, test_target_origin(&value)?);
    }
    Ok(targets)
}

impl DirectoryConfig {
    fn from_input(
        mode: GatewayMode,
        read: &impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Self> {
        let environment = if mode == GatewayMode::Test {
            read("DEPLOYMENT_ENVIRONMENT").unwrap_or_else(|| "test".into())
        } else {
            required_with("DEPLOYMENT_ENVIRONMENT", read)?
        };
        let discovery = discovery_config(mode, &environment, read)?;
        let targets = test_targets(read)?;
        Ok(Self {
            environment,
            discovery,
            targets,
        })
    }
}

impl PrivateIdentityConfig {
    fn from_input(
        mode: GatewayMode,
        read: &impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Option<Self>> {
        let service_token = deployment_value(mode, "BRIAREUS_SERVICE_TOKEN", read)?;
        service_token
            .map(|service_token| {
                Ok(Self {
                    service_token,
                    browser_client_id: required_with("OIDC_CLIENT_ID", read)?,
                })
            })
            .transpose()
    }
}

// The validated launch/identity configuration is distinct from transport and telemetry.
struct GatewayCore {
    runtime: RuntimeConfig,
    identity: Option<IdentityConfig>,
    directory: DirectoryConfig,
    private_identity: Option<PrivateIdentityConfig>,
    provisioning_token: Option<String>,
}

impl GatewayCore {
    fn from_input(
        arguments: &[String],
        read: &impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Self> {
        let runtime = RuntimeConfig::from_input(arguments, read)?;
        let identity = IdentityConfig::from_input(runtime.mode, &runtime.node, read)?;
        let directory = DirectoryConfig::from_input(runtime.mode, read)?;
        let private_identity = PrivateIdentityConfig::from_input(runtime.mode, read)?;
        let provisioning_token = deployment_value(runtime.mode, "OIDC_PROVISIONING_TOKEN", read)?;
        Ok(Self {
            runtime,
            identity,
            directory,
            private_identity,
            provisioning_token,
        })
    }

    fn validate_deployed(&self) -> anyhow::Result<()> {
        if self.runtime.mode == GatewayMode::Test {
            return Ok(());
        }
        let identity = self
            .identity
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("OIDC configuration required"))?;
        let private = self
            .private_identity
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Private identity required"))?;
        self.runtime
            .validate_deployed(identity, &self.directory, private)
    }
}

fn websocket_limit(read: &impl Fn(&str) -> Option<String>) -> anyhow::Result<usize> {
    let limit = read("GATEWAY_WS_MAX_MESSAGE_BYTES")
        .map(|value| {
            value
                .parse::<usize>()
                .map_err(|_| anyhow::anyhow!("Invalid GATEWAY_WS_MAX_MESSAGE_BYTES"))
        })
        .transpose()?
        .unwrap_or(8 * 1024 * 1024);
    anyhow::ensure!(
        (1024..=32 * 1024 * 1024).contains(&limit),
        "GATEWAY_WS_MAX_MESSAGE_BYTES outside allowed range"
    );
    Ok(limit)
}

fn metric_export_interval(
    read: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<std::time::Duration> {
    let millis = read("OTEL_METRIC_EXPORT_INTERVAL_MS")
        .map(|value| {
            value
                .parse::<u64>()
                .map_err(|_| anyhow::anyhow!("Invalid OTEL_METRIC_EXPORT_INTERVAL_MS"))
        })
        .transpose()?
        .unwrap_or(30_000);
    Ok(std::time::Duration::from_millis(millis))
}

fn telemetry_config(
    environment: &str,
    read: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<briareus_telemetry::TelemetryConfig> {
    let telemetry = briareus_telemetry::TelemetryConfig {
        endpoint: read("OTEL_ENDPOINT").unwrap_or_default(),
        bearer_token: read("OTEL_BEARER_TOKEN").unwrap_or_default(),
        environment: environment.to_owned(),
        service_name: "briareus-gateway".into(),
        scope: "gateway".into(),
        namespace: read("OTEL_NAMESPACE").unwrap_or_else(|| "briareus".into()),
        metric_interval: metric_export_interval(read)?,
    };
    telemetry.validate()?;
    Ok(telemetry)
}

fn audit_root(
    mode: GatewayMode,
    port: u16,
    read: &impl Fn(&str) -> Option<String>,
) -> std::path::PathBuf {
    if mode != GatewayMode::Test {
        return "/var/lib/briareus/gateway/audit".into();
    }
    read("HOME")
        .map(std::path::PathBuf::from)
        .filter(|home| home.is_absolute())
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("briareus-gateway-test-{}", std::process::id()))
        })
        .join(".local/state/briareus/gateway/audit")
        .join(port.to_string())
}

fn gateway_runtime_settings(
    core: &GatewayCore,
    read: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<(
    usize,
    briareus_telemetry::TelemetryConfig,
    std::path::PathBuf,
)> {
    Ok((
        websocket_limit(read)?,
        telemetry_config(&core.directory.environment, read)?,
        audit_root(core.runtime.mode, core.runtime.port, read),
    ))
}

impl GatewayConfig {
    pub(crate) fn from_env() -> anyhow::Result<Self> {
        let arguments: Vec<_> = env::args().skip(1).collect();
        // Reject non-Unicode inputs for the mode flags instead of silently ignoring them.
        for key in ["GATEWAY_TEST_MODE", "GATEWAY_TEST_TARGETS_JSON"] {
            anyhow::ensure!(
                env::var_os(key).is_none() || env::var(key).is_ok(),
                "Invalid {key}"
            );
        }
        let input: std::collections::HashMap<_, _> = env::vars_os().collect();
        Self::from_input(&arguments, |key| {
            input
                .get(std::ffi::OsStr::new(key))
                .and_then(|value| value.to_str())
                .map(str::to_owned)
        })
    }

    fn from_input(
        arguments: &[String],
        read: impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Self> {
        let core = GatewayCore::from_input(arguments, &read)?;
        core.validate_deployed()?;
        let (websocket_max_bytes, telemetry, audit_root) = gateway_runtime_settings(&core, &read)?;
        let clickhouse = clickhouse_config(&core.runtime.node, &read);
        let detail_capture = build_detail_capture(&core.runtime.node, clickhouse.is_some(), &read);
        Ok(Self {
            runtime: core.runtime,
            identity: core.identity,
            directory: core.directory,
            private_identity: core.private_identity,
            provisioning_token: core.provisioning_token,
            websocket_max_bytes,
            audit_root,
            clickhouse,
            detail_capture,
            commit: source_commit(&read),
            telemetry,
        })
    }
}

#[cfg(test)]
pub(crate) fn test_clickhouse_password() -> String {
    env::var("BRIAREUS_TEST_CH_PASSWORD").expect("test ClickHouse password")
}
