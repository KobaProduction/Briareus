//! Launch admission for the three deployment boundaries. Public release is an
//! explicit image command, not an operator-controlled authentication switch.
use crate::domain::PublicOrigin;
use briareus_oidc_verifier_rs::{MachineCredential, OidcSettings, RolesFormat};
use briareus_service_discovery_rs::{DiscoveryConfig, ServiceIdentity};
use std::{collections::BTreeMap, env, net::IpAddr};
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayMode {
    Test,
    LocalContainer,
    Public,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestedMode {
    Test,
    LocalContainer,
    Public,
    Invalid,
}

fn requested_mode(arguments: &[String], test: bool) -> RequestedMode {
    match (test, arguments) {
        (true, []) => RequestedMode::Test,
        (false, [arg]) if arg == "--local" => RequestedMode::LocalContainer,
        (false, [arg]) if arg == "--public" => RequestedMode::Public,
        _ => RequestedMode::Invalid,
    }
}

fn configured_mode(
    requested: RequestedMode,
    ip: IpAddr,
    deployment_ready: bool,
) -> anyhow::Result<GatewayMode> {
    let container_bind = ip == IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);
    match requested {
        RequestedMode::Test if ip.is_loopback() => Ok(GatewayMode::Test),
        RequestedMode::LocalContainer if container_bind && deployment_ready => {
            Ok(GatewayMode::LocalContainer)
        }
        RequestedMode::Public if container_bind && deployment_ready => Ok(GatewayMode::Public),
        _ => anyhow::bail!(
            "Gateway requires one explicit launch mode with its required network and identity configuration"
        ),
    }
}

fn launch_mode(
    arguments: &[String],
    ip: IpAddr,
    read: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<GatewayMode> {
    anyhow::ensure!(
        arguments.is_empty() || arguments == ["--public"] || arguments == ["--local"],
        "Unknown Gateway launch argument"
    );
    let requested = requested_mode(arguments, flag("GATEWAY_TEST_MODE", read)?);
    let discovery = read("VALKEY_PASSWORD").is_some_and(|v| !v.trim().is_empty());
    let oidc = read("OIDC_ISSUER_URL").is_some_and(|v| !v.trim().is_empty());
    configured_mode(requested, ip, discovery && oidc)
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

fn external_https(value: &str) -> bool {
    Url::parse(value).is_ok_and(|url| {
        url.scheme() == "https"
            && external_host(&url)
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

fn external_host(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(host)) => {
            let host = host.trim_end_matches('.');
            !host.eq_ignore_ascii_case("localhost") && !host.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(address)) => !address.is_loopback() && !address.is_unspecified(),
        Some(url::Host::Ipv6(address)) => {
            !address.is_loopback()
                && !address.is_unspecified()
                && address
                    .to_ipv4_mapped()
                    .is_none_or(|ip| !ip.is_loopback() && !ip.is_unspecified())
        }
        None => false,
    }
}

fn bind_host(read: &impl Fn(&str) -> Option<String>) -> anyhow::Result<IpAddr> {
    read("BIND_HOST")
        .unwrap_or_else(|| "127.0.0.1".into())
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid BIND_HOST"))
}

fn bind_port(read: &impl Fn(&str) -> Option<String>) -> anyhow::Result<u16> {
    let port = read("PORT")
        .unwrap_or_else(|| "18082".into())
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid PORT"))?;
    anyhow::ensure!(port != 0, "Invalid PORT");
    Ok(port)
}

pub struct RuntimeConfig {
    pub mode: GatewayMode,
    pub ip: IpAddr,
    pub port: u16,
    pub node: String,
    pub api: Option<String>,
    pub ui: Option<String>,
}

impl RuntimeConfig {
    fn from_input(
        arguments: &[String],
        read: &impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Self> {
        let ip = bind_host(read)?;
        let mode = launch_mode(arguments, ip, read)?;
        if mode != GatewayMode::Test {
            anyhow::ensure!(
                read("GATEWAY_TEST_TARGETS_JSON").is_none(),
                "Deployed Gateway forbids test fixture target overrides"
            );
        }
        Ok(Self {
            mode,
            ip,
            port: bind_port(read)?,
            node: required_with("BRIAREUS_NODE_ID", read)?,
            api: optional_with("CONTROL_PANEL_URL", read)?,
            ui: optional_with("CONTROL_PANEL_UI_URL", read)?,
        })
    }

    /// Validate cross-field deployment invariants over parsed, owned inputs.
    /// No environment reads or second credential/configuration parser.
    fn validate_deployed(
        &self,
        identity: &IdentityConfig,
        directory: &DirectoryConfig,
        private: &PrivateIdentityConfig,
    ) -> anyhow::Result<()> {
        Self::validate_client_ids(identity, private)?;
        match self.mode {
            GatewayMode::Test => Ok(()),
            GatewayMode::LocalContainer => Self::validate_local_origin(identity),
            GatewayMode::Public => self.validate_public_settings(identity, directory),
        }
    }

    fn validate_client_ids(
        identity: &IdentityConfig,
        private: &PrivateIdentityConfig,
    ) -> anyhow::Result<()> {
        let audience = &identity.settings.audience;
        let panel_id = &private.browser_client_id;
        anyhow::ensure!(
            panel_id != audience,
            "Public client and audience must be distinct"
        );
        if let VerificationStrategy::Introspection(credential) = &identity.strategy {
            let client_id = credential.client_id();
            anyhow::ensure!(
                client_id != panel_id.as_str() && client_id != audience.as_str(),
                "Resource client and public client/audience must be distinct"
            );
        }
        Ok(())
    }

    fn validate_local_origin(identity: &IdentityConfig) -> anyhow::Result<()> {
        let url = Url::parse(identity.origin.url())?;
        anyhow::ensure!(
            url.host_str().is_some_and(|host| {
                matches!(host, "localhost" | "127.0.0.1" | "[::1]") || host.ends_with(".localhost")
            }),
            "Local Gateway requires a loopback public origin"
        );
        Ok(())
    }

    fn validate_public_settings(
        &self,
        identity: &IdentityConfig,
        directory: &DirectoryConfig,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.port == 8000,
            "Public Gateway must use the private service port 8000"
        );
        anyhow::ensure!(
            external_https(identity.origin.url()) && external_https(&identity.settings.issuer),
            "Public Gateway requires HTTPS public origin and issuer"
        );
        self.validate_public_panel_origins()?;
        anyhow::ensure!(
            directory
                .discovery
                .as_ref()
                .is_some_and(|config| config.valkey_url == "redis://valkey:6379/0"),
            "Public Gateway requires canonical private Valkey endpoint"
        );
        Ok(())
    }

    fn validate_public_panel_origins(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.api
                .as_deref()
                .is_none_or(|url| url == "http://control-panel-api:8000")
                && self
                    .ui
                    .as_deref()
                    .is_none_or(|url| url == "http://control-panel-ui:8080"),
            "Public Gateway requires canonical private Control Panel endpoints when configured"
        );
        Ok(())
    }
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

fn validate_clickhouse_url(url: &str) -> anyhow::Result<()> {
    let parsed = url::Url::parse(&url)?;
    anyhow::ensure!(
        parsed.scheme() == "http"
            && matches!(
                parsed.host_str(),
                Some("clickhouse" | "127.0.0.1" | "localhost")
            )
            && parsed.port_or_known_default() == Some(8123)
            && parsed.path() == "/"
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.query().is_none()
            && parsed.fragment().is_none(),
        "invalid private ClickHouse endpoint"
    );
    Ok(())
}

fn clickhouse_config(
    node: &str,
    read: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<Option<ClickHouseConfig>> {
    let Some(url) = read("CLICKHOUSE_URL").filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    validate_clickhouse_url(&url)?;
    let user = read("CLICKHOUSE_USERNAME")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("ClickHouse username required"))?;
    let password = read("CLICKHOUSE_PASSWORD")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("ClickHouse password required"))?;
    Ok(Some(ClickHouseConfig {
        url,
        user,
        password,
        node: node.into(),
    }))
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

fn build_detail_capture(node: &str, read: &impl Fn(&str) -> Option<String>) -> DetailCaptureConfig {
    DetailCaptureConfig {
        node: node.into(),
        selection: read("GATEWAY_MCP_DETAIL_CAPTURE").filter(|s| !s.is_empty()),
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
        let detail_capture = build_detail_capture(&core.runtime.node, &read);
        let clickhouse = clickhouse_config(&core.runtime.node, &read)?;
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
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn test_environment() -> BTreeMap<&'static str, &'static str> {
        BTreeMap::from([
            ("GATEWAY_TEST_MODE", "true"),
            ("BRIAREUS_NODE_ID", "test"),
            ("CONTROL_PANEL_URL", "http://127.0.0.1:1"),
            ("CONTROL_PANEL_UI_URL", "http://127.0.0.1:2"),
            ("OIDC_ISSUER_URL", "http://127.0.0.1:3"),
            ("OIDC_AUDIENCE", "project"),
            ("SERVICE_URL_GATEWAY", "http://127.0.0.1:4"),
            ("GATEWAY_WS_MAX_MESSAGE_BYTES", "4096"),
        ])
    }

    fn config_for_test_env(env: &BTreeMap<&str, &str>) -> anyhow::Result<GatewayConfig> {
        GatewayConfig::from_input(&[], |key| env.get(key).map(|value| (*value).to_owned()))
    }

    #[test]
    fn typed_configuration_is_independent_of_process_environment() {
        let config = config_for_test_env(&test_environment()).unwrap();
        assert_eq!(config.runtime.mode, GatewayMode::Test);
        assert_eq!(config.websocket_max_bytes, 4096);
        assert!(matches!(
            config.identity.unwrap().strategy,
            VerificationStrategy::Jwt
        ));
        assert!(config.directory.discovery.is_none());
    }

    #[test]
    fn test_configuration_rejects_retired_or_missing_public_origin() {
        let mut env = test_environment();
        env.remove("SERVICE_URL_GATEWAY");
        env.insert("MCP_PUBLIC_BASE_URL", "http://127.0.0.1:4");
        assert!(config_for_test_env(&env).is_err());
        env.insert("SERVICE_URL_GATEWAY", "");
        assert!(config_for_test_env(&env).is_err());
    }

    #[test]
    fn test_configuration_validates_transport_limits_and_verification_mode() {
        let mut env = test_environment();
        env.insert("GATEWAY_WS_MAX_MESSAGE_BYTES", "1");
        assert!(config_for_test_env(&env).is_err());
        env.insert("GATEWAY_WS_MAX_MESSAGE_BYTES", "4096");
        env.insert("OIDC_TOKEN_VERIFICATION", "unsupported");
        assert!(config_for_test_env(&env).is_err());
    }

    fn basic_runtime_environment() -> BTreeMap<&'static str, &'static str> {
        BTreeMap::from([("GATEWAY_TEST_MODE", "true"), ("BRIAREUS_NODE_ID", "test")])
    }

    fn runtime_for_test_env(env: &BTreeMap<&str, &str>) -> anyhow::Result<RuntimeConfig> {
        RuntimeConfig::from_input(&[], &|name| env.get(name).map(|value| (*value).to_owned()))
    }

    #[test]
    fn optional_panel_proxies_do_not_gate_local_gateway_startup() {
        let mut env = basic_runtime_environment();
        let without_panel = runtime_for_test_env(&env).unwrap();
        assert_eq!(without_panel.mode, GatewayMode::Test);
        assert!(without_panel.api.is_none());
        assert!(without_panel.ui.is_none());
        env.insert("CONTROL_PANEL_URL", "http://127.0.0.1:1");
        env.insert("CONTROL_PANEL_UI_URL", "http://127.0.0.1:2");
        let configured = runtime_for_test_env(&env).unwrap();
        assert_eq!(configured.api.as_deref(), Some("http://127.0.0.1:1"));
        assert_eq!(configured.ui.as_deref(), Some("http://127.0.0.1:2"));
        env.remove("CONTROL_PANEL_URL");
        let ui_only = runtime_for_test_env(&env).unwrap();
        assert!(ui_only.api.is_none());
        assert!(ui_only.ui.is_some());
    }

    #[test]
    fn malformed_optional_panel_proxies_are_denied() {
        let mut env = basic_runtime_environment();
        for invalid in ["", " ", " http://127.0.0.1:1", "http://127.0.0.1:1 "] {
            env.insert("CONTROL_PANEL_URL", invalid);
            assert!(
                runtime_for_test_env(&env).is_err(),
                "accepted invalid Panel origin: {invalid:?}"
            );
        }
    }

    #[test]
    fn revision_prefers_deployed_source() {
        assert_eq!(
            source_commit(|key| match key {
                "SOURCE_COMMIT" => Some("deployed-sha".into()),
                "BUILD_SHA" => Some("fixture-sha".into()),
                _ => None,
            }),
            "deployed-sha"
        );
        assert_eq!(
            source_commit(|key| (key == "BUILD_SHA").then(|| "fixture-sha".into())),
            "fixture-sha"
        );
        assert_eq!(source_commit(|_| None), "unknown");
    }

    fn requested_from_bits(bits: u8) -> RequestedMode {
        match bits {
            1 => RequestedMode::Test,
            2 => RequestedMode::LocalContainer,
            4 => RequestedMode::Public,
            _ => RequestedMode::Invalid,
        }
    }

    fn expected_mode(bits: u8, ip: IpAddr, ready: bool) -> Option<GatewayMode> {
        match bits {
            1 if ip.is_loopback() => Some(GatewayMode::Test),
            2 if ip.is_unspecified() && ready => Some(GatewayMode::LocalContainer),
            4 if ip.is_unspecified() && ready => Some(GatewayMode::Public),
            _ => None,
        }
    }

    #[test]
    fn only_explicit_and_unmixed_modes_are_admitted() {
        for bits in 0..8 {
            for ip in [Ipv4Addr::LOCALHOST.into(), Ipv4Addr::UNSPECIFIED.into()] {
                for (discovery, oidc) in
                    [(false, false), (false, true), (true, false), (true, true)]
                {
                    let ready = discovery && oidc;
                    assert_eq!(
                        configured_mode(requested_from_bits(bits), ip, ready).ok(),
                        expected_mode(bits, ip, ready)
                    );
                }
            }
        }
    }

    #[test]
    fn command_line_selects_explicit_modes() {
        assert_eq!(requested_mode(&[], true), RequestedMode::Test);
        assert_eq!(
            requested_mode(&["--local".into()], false),
            RequestedMode::LocalContainer
        );
        assert_eq!(
            requested_mode(&["--public".into()], false),
            RequestedMode::Public
        );
    }

    #[test]
    fn command_line_rejects_missing_or_mixed_modes() {
        assert_eq!(requested_mode(&[], false), RequestedMode::Invalid);
        assert_eq!(
            requested_mode(&["--public".into()], true),
            RequestedMode::Invalid
        );
        assert_eq!(
            requested_mode(&["--local".into()], true),
            RequestedMode::Invalid
        );
        assert_eq!(
            requested_mode(&["--local".into(), "--public".into()], false),
            RequestedMode::Invalid
        );
    }

    fn public_config(read: impl Fn(&str) -> Option<String>) -> anyhow::Result<GatewayConfig> {
        GatewayConfig::from_input(&["--public".into()], |key| {
            read(key).or_else(|| {
                Some(
                    match key {
                        "BIND_HOST" => "0.0.0.0",
                        "PORT" => "8000",
                        "BRIAREUS_NODE_ID" => "fixture-node",
                        _ => return None,
                    }
                    .to_owned(),
                )
            })
        })
    }

    fn public_fixture_value(key: &str, environment: &str) -> Option<String> {
        match key {
            "DEPLOYMENT_ENVIRONMENT" => Some(environment.to_owned()),
            "OIDC_ISSUER_URL" => Some("https://auth.example".into()),
            "SERVICE_URL_GATEWAY" => Some("https://gateway.example".into()),
            "VALKEY_URL" => Some("redis://valkey:6379/0".into()),
            "OIDC_CLIENT_ID" => Some("synthetic-public".into()),
            "OIDC_PROVISIONING_TOKEN"
            | "OIDC_AUDIENCE"
            | "BRIAREUS_SERVICE_TOKEN"
            | "VALKEY_PASSWORD" => Some("synthetic-value".into()),
            _ => None,
        }
    }

    #[test]
    fn public_mode_preserves_existing_named_deployment_environments() {
        for label in ["production", "staging", "morshansk"] {
            let config = public_config(|key| public_fixture_value(key, label)).unwrap();
            assert!(config.runtime.api.is_none());
            assert!(config.runtime.ui.is_none());
            let discovery = config
                .directory
                .discovery
                .as_ref()
                .expect("public discovery");
            assert_eq!(discovery.environment, label);
            assert!(briareus_service_discovery_rs::DiscoveryReader::new(discovery).is_ok());
        }
    }

    #[test]
    fn public_mode_rejects_invalid_environment_or_insecure_origin() {
        for label in ["", " morshansk"] {
            assert!(public_config(|key| public_fixture_value(key, label)).is_err());
        }
        assert!(
            public_config(|key| {
                if key == "SERVICE_URL_GATEWAY" {
                    Some("http://gateway.example".into())
                } else {
                    public_fixture_value(key, "morshansk")
                }
            })
            .is_err()
        );
    }

    #[test]
    fn public_panel_origins_are_validated_only_when_configured() {
        let config = public_config(|key| match key {
            "CONTROL_PANEL_URL" => Some("http://control-panel-api:8000".into()),
            "CONTROL_PANEL_UI_URL" => Some("http://control-panel-ui:8080".into()),
            _ => public_fixture_value(key, "production"),
        })
        .unwrap();
        assert!(config.runtime.api.is_some());
        assert!(config.runtime.ui.is_some());
    }

    #[test]
    fn public_panel_ui_rejects_noncanonical_endpoint() {
        assert!(
            public_config(|key| match key {
                "CONTROL_PANEL_UI_URL" => Some("http://outside.test:8080".into()),
                _ => public_fixture_value(key, "production"),
            })
            .is_err()
        );
    }

    #[test]
    fn public_panel_api_rejects_noncanonical_endpoints() {
        for origin in [
            "http://outside.test:8000",
            "",
            " http://control-panel-api:8000",
        ] {
            assert!(
                public_config(|key| match key {
                    "CONTROL_PANEL_URL" => Some(origin.into()),
                    _ => public_fixture_value(key, "production"),
                })
                .is_err()
            );
        }
    }

    fn public_credentials() -> std::collections::HashMap<&'static str, &'static str> {
        std::collections::HashMap::from([
            ("DEPLOYMENT_ENVIRONMENT", "production"),
            ("OIDC_ISSUER_URL", "https://auth.example"),
            ("SERVICE_URL_GATEWAY", "https://gateway.example"),
            ("VALKEY_URL", "redis://valkey:6379/0"),
            ("VALKEY_PASSWORD", "synthetic-cache"),
            ("BRIAREUS_SERVICE_TOKEN", "synthetic-service"),
            ("OIDC_PROVISIONING_TOKEN", "synthetic-provisioner"),
            ("OIDC_AUDIENCE", "synthetic-project"),
            ("OIDC_CLIENT_ID", "synthetic-public"),
            ("OIDC_TOKEN_VERIFICATION", "jwt"),
        ])
    }

    fn config_for_credentials(
        env: &std::collections::HashMap<&str, &str>,
    ) -> anyhow::Result<GatewayConfig> {
        public_config(|key| env.get(key).map(|value| (*value).to_owned()))
    }

    #[test]
    fn deployed_jwt_credentials_are_independent_of_machine_credentials() {
        assert!(config_for_credentials(&public_credentials()).is_ok());
    }

    #[test]
    fn retired_introspection_client_aliases_cannot_replace_the_application_key() {
        let mut env = public_credentials();
        env.insert("OIDC_TOKEN_VERIFICATION", "introspection");
        env.insert("OIDC_INTROSPECTION_CLIENT_ID", "legacy-resource");
        env.insert(
            "OIDC_INTROSPECTION_CLIENT_SECRET",
            "synthetic-legacy-secret",
        );
        let failure = config_for_credentials(&env)
            .err()
            .expect("missing application key");
        assert!(
            failure
                .to_string()
                .contains("MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL")
        );
        env.insert("MACHINE_OAUTH_CLIENT_ID", "synthetic-machine");
        env.insert("MACHINE_OAUTH_CLIENT_SECRET", "synthetic-machine-secret");
        assert!(config_for_credentials(&env).is_err());
    }

    #[test]
    fn introspection_rejects_malformed_application_key() {
        let mut env = public_credentials();
        env.insert("OIDC_TOKEN_VERIFICATION", "introspection");
        env.insert(
            "MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL",
            "not-an-application-key",
        );
        assert!(config_for_credentials(&env).is_err());
    }

    #[test]
    fn public_browser_client_rejects_retired_panel_client_alias() {
        let mut env = public_credentials();
        env.remove("OIDC_CLIENT_ID");
        env.insert("OIDC_PANEL_CLIENT_ID", "synthetic-public");
        let failure = config_for_credentials(&env)
            .err()
            .expect("invalid configuration");
        assert!(failure.to_string().contains("OIDC_CLIENT_ID"));
    }

    #[test]
    fn public_origins_cannot_be_insecure_or_loopback() {
        assert!(external_https("https://auth.example/realms/briareus"));
        for url in [
            "http://auth.example",
            "https://localhost",
            "https://127.0.0.1",
            "https://127.0.0.2",
            "https://localhost.",
            "https://0.0.0.0",
            "https://[::ffff:127.0.0.1]",
            "https://example.localhost",
            "https://[::1]",
            "https://user:pass@auth.example",
            "https://auth.example?x=y",
            "https://auth.example#fragment",
        ] {
            assert!(!external_https(url), "{url}");
        }
    }
}
