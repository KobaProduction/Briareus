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

pub fn configured_mode(
    test: bool,
    local: bool,
    public: bool,
    ip: IpAddr,
    discovery: bool,
    oidc: bool,
) -> anyhow::Result<GatewayMode> {
    let container_bind = ip == IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);
    match (test, local, public) {
        (true, false, false) if ip.is_loopback() => Ok(GatewayMode::Test),
        (false, true, false) if container_bind && discovery && oidc => {
            Ok(GatewayMode::LocalContainer)
        }
        (false, false, true) if container_bind && discovery && oidc => Ok(GatewayMode::Public),
        _ => anyhow::bail!(
            "Gateway requires one explicit launch mode with its required network and identity configuration"
        ),
    }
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
    url::Url::parse(value).is_ok_and(|url| {
        url.scheme() == "https"
            && match url.host() {
                Some(url::Host::Domain(host)) => {
                    let host = host.trim_end_matches('.');
                    !host.eq_ignore_ascii_case("localhost") && !host.ends_with(".localhost")
                }
                Some(url::Host::Ipv4(address)) => {
                    !address.is_loopback() && !address.is_unspecified()
                }
                Some(url::Host::Ipv6(address)) => {
                    !address.is_loopback()
                        && !address.is_unspecified()
                        && address
                            .to_ipv4_mapped()
                            .is_none_or(|ip| !ip.is_loopback() && !ip.is_unspecified())
                }
                None => false,
            }
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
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
        anyhow::ensure!(
            arguments.is_empty() || arguments == ["--public"] || arguments == ["--local"],
            "Unknown Gateway launch argument"
        );
        let ip: IpAddr = read("BIND_HOST")
            .unwrap_or_else(|| "127.0.0.1".into())
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid BIND_HOST"))?;
        let mode = configured_mode(
            flag("GATEWAY_TEST_MODE", read)?,
            arguments == ["--local"],
            arguments == ["--public"],
            ip,
            read("VALKEY_PASSWORD").is_some_and(|v| !v.trim().is_empty()),
            read("OIDC_ISSUER_URL").is_some_and(|v| !v.trim().is_empty()),
        )?;
        if mode != GatewayMode::Test {
            anyhow::ensure!(
                read("GATEWAY_TEST_TARGETS_JSON").is_none(),
                "Deployed Gateway forbids test fixture target overrides"
            );
        }
        let port: u16 = read("PORT")
            .unwrap_or_else(|| "18082".into())
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid PORT"))?;
        anyhow::ensure!(port != 0, "Invalid PORT");
        Ok(Self {
            mode,
            ip,
            port,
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
        let origin = identity.origin.url();
        if self.mode == GatewayMode::LocalContainer {
            let url = url::Url::parse(origin)?;
            anyhow::ensure!(
                url.host_str().is_some_and(|host| {
                    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
                        || host.ends_with(".localhost")
                }),
                "Local Gateway requires a loopback public origin"
            );
        }
        if self.mode == GatewayMode::Public {
            anyhow::ensure!(
                self.port == 8000,
                "Public Gateway must use the private service port 8000"
            );
            // DEPLOYMENT_ENVIRONMENT remains a validated deployment/discovery namespace,
            // not a security classification or a hard-coded node allowlist.
            anyhow::ensure!(
                external_https(origin) && external_https(&identity.settings.issuer),
                "Public Gateway requires HTTPS public origin and issuer"
            );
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
            anyhow::ensure!(
                directory
                    .discovery
                    .as_ref()
                    .is_some_and(|discovery| discovery.valkey_url == "redis://valkey:6379/0"),
                "Public Gateway requires canonical private Valkey endpoint"
            );
        }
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
pub(crate) struct GatewayConfig {
    pub runtime: RuntimeConfig,
    pub identity: Option<IdentityConfig>,
    pub directory: DirectoryConfig,
    pub private_identity: Option<PrivateIdentityConfig>,
    pub provisioning_token: Option<String>,
    pub websocket_max_bytes: usize,
    pub audit_root: std::path::PathBuf,
    pub commit: String,
    pub telemetry: briareus_telemetry::TelemetryConfig,
}

fn source_commit(read: impl Fn(&str) -> Option<String>) -> String {
    read("SOURCE_COMMIT")
        .filter(|value| !value.trim().is_empty())
        .or_else(|| read("BUILD_SHA").filter(|value| !value.trim().is_empty()))
        .unwrap_or_else(|| "unknown".into())
}

impl IdentityConfig {
    fn from_input(
        mode: GatewayMode,
        node: &str,
        read: &impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Option<Self>> {
        let issuer = if mode == GatewayMode::Test {
            read("OIDC_ISSUER_URL")
        } else {
            Some(required_with("OIDC_ISSUER_URL", read)?)
        };
        let Some(issuer) = issuer else {
            return Ok(None);
        };
        let audience = required_with("OIDC_AUDIENCE", read)?;
        let organization = read("OIDC_ROLES_ORGANIZATION_ID").unwrap_or_default();
        let (roles_format, roles_claim_path) = if organization.is_empty() {
            (RolesFormat::List, vec!["roles".into()])
        } else {
            (
                RolesFormat::OrganizationGrants,
                vec![format!("urn:zitadel:iam:org:project:{audience}:roles")],
            )
        };
        let origin = PublicOrigin::parse(&required_with("SERVICE_URL_GATEWAY", read)?)?;
        let strategy = match read("OIDC_TOKEN_VERIFICATION").as_deref().unwrap_or("jwt") {
            "jwt" => VerificationStrategy::Jwt,
            "introspection" => {
                VerificationStrategy::Introspection(MachineCredential::from_application_json(
                    &required_with("MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL", read)?,
                    &issuer,
                )?)
            }
            _ => anyhow::bail!("Unsupported OIDC_TOKEN_VERIFICATION"),
        };
        let algorithms = read("OIDC_JWT_ALGORITHMS")
            .unwrap_or_else(|| "RS256".into())
            .split(',')
            .map(|value| value.trim().to_owned())
            .collect();
        Ok(Some(Self {
            settings: OidcSettings {
                issuer,
                audience,
                required_role: node.to_owned(),
                roles_claim_path,
                roles_format,
                roles_organization_id: organization,
                algorithms,
            },
            origin,
            strategy,
        }))
    }
}

impl DirectoryConfig {
    fn from_input(
        mode: GatewayMode,
        read: &impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Self> {
        let (environment, password) = if mode == GatewayMode::Test {
            (
                read("DEPLOYMENT_ENVIRONMENT").unwrap_or_else(|| "test".into()),
                read("VALKEY_PASSWORD").unwrap_or_default(),
            )
        } else {
            (
                required_with("DEPLOYMENT_ENVIRONMENT", read)?,
                required_with("VALKEY_PASSWORD", read)?,
            )
        };
        let valkey_url = if mode == GatewayMode::Public {
            required_with("VALKEY_URL", read)?
        } else {
            read("VALKEY_URL").unwrap_or_else(|| "redis://valkey:6379/0".into())
        };
        let discovery = (!password.is_empty()).then(|| DiscoveryConfig {
            enabled: true,
            valkey_url,
            username: read("VALKEY_USERNAME").unwrap_or_else(|| "default".into()),
            password,
            namespace: read("VALKEY_NAMESPACE").unwrap_or_else(|| "briareus:v1".into()),
            environment: environment.clone(),
        });
        let mut targets = BTreeMap::new();
        if let Some(value) = read("GATEWAY_TEST_TARGETS_JSON") {
            let supplied: BTreeMap<String, String> = serde_json::from_str(&value)
                .map_err(|_| anyhow::anyhow!("Invalid test target map"))?;
            anyhow::ensure!(supplied.len() <= 25, "Too many test service targets");
            for (key, value) in supplied {
                ServiceIdentity::new(&key, "Fixture", "svc")?;
                let url = Url::parse(&value)
                    .map_err(|_| anyhow::anyhow!("Invalid test target origin"))?;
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
                targets.insert(key, url);
            }
        }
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
        let service_token = if mode == GatewayMode::Test {
            read("BRIAREUS_SERVICE_TOKEN")
        } else {
            Some(required_with("BRIAREUS_SERVICE_TOKEN", read)?)
        };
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
        let runtime = RuntimeConfig::from_input(arguments, &read)?;
        let identity = IdentityConfig::from_input(runtime.mode, &runtime.node, &read)?;
        let directory = DirectoryConfig::from_input(runtime.mode, &read)?;
        let private_identity = PrivateIdentityConfig::from_input(runtime.mode, &read)?;
        let provisioning_token = if runtime.mode == GatewayMode::Test {
            read("OIDC_PROVISIONING_TOKEN")
        } else {
            Some(required_with("OIDC_PROVISIONING_TOKEN", &read)?)
        };
        if runtime.mode != GatewayMode::Test {
            runtime.validate_deployed(
                identity
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("OIDC configuration required"))?,
                &directory,
                private_identity
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("Private identity required"))?,
            )?;
        }

        let websocket_max_bytes = read("GATEWAY_WS_MAX_MESSAGE_BYTES")
            .map(|value| {
                value
                    .parse::<usize>()
                    .map_err(|_| anyhow::anyhow!("Invalid GATEWAY_WS_MAX_MESSAGE_BYTES"))
            })
            .transpose()?
            .unwrap_or(8 * 1024 * 1024);
        anyhow::ensure!(
            (1024..=32 * 1024 * 1024).contains(&websocket_max_bytes),
            "GATEWAY_WS_MAX_MESSAGE_BYTES outside allowed range"
        );
        let telemetry = briareus_telemetry::TelemetryConfig {
            endpoint: read("OTEL_ENDPOINT").unwrap_or_default(),
            bearer_token: read("OTEL_BEARER_TOKEN").unwrap_or_default(),
            environment: directory.environment.clone(),
            service_name: "briareus-gateway".into(),
            scope: "gateway".into(),
            namespace: read("OTEL_NAMESPACE").unwrap_or_else(|| "briareus".into()),
            metric_interval: std::time::Duration::from_millis(
                read("OTEL_METRIC_EXPORT_INTERVAL_MS")
                    .map(|value| {
                        value
                            .parse::<u64>()
                            .map_err(|_| anyhow::anyhow!("Invalid OTEL_METRIC_EXPORT_INTERVAL_MS"))
                    })
                    .transpose()?
                    .unwrap_or(30_000),
            ),
        };
        telemetry.validate()?;
        // Configuration is the only layer allowed to read process environment.
        // Test fixtures use a private path; production audit storage is fixed.
        let audit_root = if runtime.mode == GatewayMode::Test {
            read("HOME")
                .map(std::path::PathBuf::from)
                .filter(|home| home.is_absolute())
                .unwrap_or_else(|| {
                    std::env::temp_dir()
                        .join(format!("briareus-gateway-test-{}", std::process::id()))
                })
                .join(".local/state/briareus/gateway/audit")
                .join(runtime.port.to_string())
        } else {
            std::path::PathBuf::from("/var/lib/briareus/gateway/audit")
        };
        Ok(Self {
            runtime,
            identity,
            directory,
            private_identity,
            provisioning_token,
            websocket_max_bytes,
            audit_root,
            commit: source_commit(&read),
            telemetry,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn typed_configuration_is_independent_of_process_environment() {
        let mut input = BTreeMap::from([
            ("GATEWAY_TEST_MODE", "true"),
            ("BRIAREUS_NODE_ID", "test"),
            ("CONTROL_PANEL_URL", "http://127.0.0.1:1"),
            ("CONTROL_PANEL_UI_URL", "http://127.0.0.1:2"),
            ("OIDC_ISSUER_URL", "http://127.0.0.1:3"),
            ("OIDC_AUDIENCE", "project"),
            ("SERVICE_URL_GATEWAY", "http://127.0.0.1:4"),
            ("GATEWAY_WS_MAX_MESSAGE_BYTES", "4096"),
        ]);
        let load = |input: &BTreeMap<&str, &str>| {
            GatewayConfig::from_input(&[], |key| input.get(key).map(|value| value.to_string()))
        };
        let config = load(&input).unwrap();
        assert_eq!(config.runtime.mode, GatewayMode::Test);
        assert_eq!(config.websocket_max_bytes, 4096);
        assert!(matches!(
            config.identity.unwrap().strategy,
            VerificationStrategy::Jwt
        ));
        assert!(config.directory.discovery.is_none());
        // A retired origin alias must never configure Gateway.
        input.remove("SERVICE_URL_GATEWAY");
        input.insert("MCP_PUBLIC_BASE_URL", "http://127.0.0.1:4");
        assert!(load(&input).is_err());
        input.insert("SERVICE_URL_GATEWAY", "");
        assert!(load(&input).is_err());
        input.insert("SERVICE_URL_GATEWAY", "http://127.0.0.1:4");
        input.remove("MCP_PUBLIC_BASE_URL");
        input.insert("GATEWAY_WS_MAX_MESSAGE_BYTES", "1");
        assert!(load(&input).is_err());
        input.insert("GATEWAY_WS_MAX_MESSAGE_BYTES", "4096");
        input.insert("OIDC_TOKEN_VERIFICATION", "unsupported");
        assert!(load(&input).is_err());
    }

    #[test]
    fn optional_panel_proxies_do_not_gate_local_gateway_startup() {
        let mut env = BTreeMap::from([("GATEWAY_TEST_MODE", "true"), ("BRIAREUS_NODE_ID", "test")]);
        let read = |vars: &BTreeMap<&str, &str>| {
            RuntimeConfig::from_input(&[], &|name| vars.get(name).map(|v| (*v).to_owned()))
        };
        let without_panel = read(&env).unwrap();
        assert_eq!(without_panel.mode, GatewayMode::Test);
        assert!(without_panel.api.is_none());
        assert!(without_panel.ui.is_none());

        env.insert("CONTROL_PANEL_URL", "http://127.0.0.1:1");
        env.insert("CONTROL_PANEL_UI_URL", "http://127.0.0.1:2");
        let configured = read(&env).unwrap();
        assert_eq!(configured.api.as_deref(), Some("http://127.0.0.1:1"));
        assert_eq!(configured.ui.as_deref(), Some("http://127.0.0.1:2"));
        env.remove("CONTROL_PANEL_URL");
        let ui_only = read(&env).unwrap();
        assert!(ui_only.api.is_none());
        assert!(ui_only.ui.is_some());

        for invalid in ["", " ", " http://127.0.0.1:1", "http://127.0.0.1:1 "] {
            env.insert("CONTROL_PANEL_URL", invalid);
            assert!(
                read(&env).is_err(),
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

    #[test]
    fn only_explicit_and_unmixed_modes_are_admitted() {
        let local = Ipv4Addr::LOCALHOST.into();
        let any = Ipv4Addr::UNSPECIFIED.into();
        for bits in 0..8 {
            let (s, p, r) = (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0);
            for address in [local, any] {
                for discovery in [false, true] {
                    for oidc in [false, true] {
                        let expected = match (bits, address, discovery, oidc) {
                            (1, a, _, _) if a == local => Some(GatewayMode::Test),
                            (2, a, true, true) if a == any => Some(GatewayMode::LocalContainer),
                            (4, a, true, true) if a == any => Some(GatewayMode::Public),
                            _ => None,
                        };
                        assert_eq!(
                            configured_mode(s, p, r, address, discovery, oidc).ok(),
                            expected
                        );
                    }
                }
            }
        }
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

    #[test]
    fn public_mode_preserves_existing_named_deployment_environments() {
        let read = |key: &str, environment: &str| match key {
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
        };
        for label in ["production", "staging", "morshansk"] {
            let without_panel = public_config(|key| read(key, label)).unwrap();
            assert!(without_panel.runtime.api.is_none());
            assert!(without_panel.runtime.ui.is_none());
            // The namespace owner, rather than a mode-specific allowlist,
            // accepts the same label and scopes the discovery reader to it.
            assert!(
                briareus_service_discovery_rs::DiscoveryReader::new(
                    &briareus_service_discovery_rs::DiscoveryConfig {
                        enabled: true,
                        valkey_url: "redis://valkey:6379/0".into(),
                        username: "default".into(),
                        password: "synthetic-value".into(),
                        namespace: "briareus:v1".into(),
                        environment: label.into(),
                    }
                )
                .is_ok()
            );
        }
        for label in ["", " morshansk"] {
            assert!(public_config(|key| read(key, label)).is_err());
        }
        assert!(
            public_config(|key| {
                if key == "SERVICE_URL_GATEWAY" {
                    Some("http://gateway.example".into())
                } else {
                    read(key, "morshansk")
                }
            })
            .is_err()
        );
    }

    #[test]
    fn public_panel_origins_are_validated_only_when_configured() {
        let base = |key: &str| match key {
            "DEPLOYMENT_ENVIRONMENT" => Some("production".into()),
            "OIDC_ISSUER_URL" => Some("https://auth.example".into()),
            "SERVICE_URL_GATEWAY" => Some("https://gateway.example".into()),
            "VALKEY_URL" => Some("redis://valkey:6379/0".into()),
            "OIDC_CLIENT_ID" => Some("synthetic-public".into()),
            "OIDC_PROVISIONING_TOKEN"
            | "OIDC_AUDIENCE"
            | "BRIAREUS_SERVICE_TOKEN"
            | "VALKEY_PASSWORD" => Some("synthetic-value".into()),
            _ => None,
        };
        let config = public_config(|key| match key {
            "CONTROL_PANEL_URL" => Some("http://control-panel-api:8000".into()),
            "CONTROL_PANEL_UI_URL" => Some("http://control-panel-ui:8080".into()),
            _ => base(key),
        })
        .unwrap();
        assert!(config.runtime.api.is_some());
        assert!(config.runtime.ui.is_some());
        assert!(
            public_config(|key| match key {
                "CONTROL_PANEL_UI_URL" => Some("http://outside.test:8080".into()),
                _ => base(key),
            })
            .is_err()
        );
        for origin in [
            "http://outside.test:8000",
            "",
            " http://control-panel-api:8000",
        ] {
            assert!(
                public_config(|key| match key {
                    "CONTROL_PANEL_URL" => Some(origin.into()),
                    _ => base(key),
                })
                .is_err()
            );
        }
    }

    #[test]
    fn deployed_machine_credentials_are_independent_and_have_no_legacy_alias() {
        let mut env = std::collections::HashMap::from([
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
        ]);
        assert!(public_config(|key| env.get(key).map(|s| s.to_string())).is_ok());

        env.insert("OIDC_TOKEN_VERIFICATION", "introspection");
        env.insert("OIDC_INTROSPECTION_CLIENT_ID", "legacy-resource");
        env.insert(
            "OIDC_INTROSPECTION_CLIENT_SECRET",
            "synthetic-legacy-secret",
        );
        let validate = |env: &std::collections::HashMap<&str, &str>| {
            public_config(|key| env.get(key).map(|s| s.to_string()))
        };
        assert!(
            validate(&env)
                .err()
                .expect("missing key")
                .to_string()
                .contains("MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL")
        );
        env.insert("MACHINE_OAUTH_CLIENT_ID", "synthetic-machine");
        env.insert("MACHINE_OAUTH_CLIENT_SECRET", "synthetic-machine-secret");
        assert!(validate(&env).is_err());
        env.insert(
            "MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL",
            "not-an-application-key",
        );
        assert!(validate(&env).is_err());
        env.insert("OIDC_TOKEN_VERIFICATION", "jwt");
        env.remove("OIDC_CLIENT_ID");
        env.insert("OIDC_PANEL_CLIENT_ID", "synthetic-public");
        assert!(
            validate(&env)
                .err()
                .expect("invalid configuration")
                .to_string()
                .contains("OIDC_CLIENT_ID")
        );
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
