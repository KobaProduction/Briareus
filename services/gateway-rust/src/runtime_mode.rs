//! Launch admission for the three deployment boundaries. Public release is an
//! explicit image command, not an operator-controlled authentication switch.
use std::{env, net::IpAddr};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayMode {
    LocalShadow,
    LocalContainer,
    Public,
}

pub fn configured_mode(
    shadow: bool,
    local: bool,
    public: bool,
    ip: IpAddr,
    discovery: bool,
    oidc: bool,
) -> anyhow::Result<GatewayMode> {
    let container_bind = ip == IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);
    match (shadow, local, public) {
        (true, false, false) if ip.is_loopback() => Ok(GatewayMode::LocalShadow),
        (false, true, false) if container_bind && discovery && oidc => {
            Ok(GatewayMode::LocalContainer)
        }
        (false, false, true) if container_bind && discovery && oidc => Ok(GatewayMode::Public),
        _ => anyhow::bail!(
            "Rust Gateway requires one explicit launch mode with its required network and identity configuration"
        ),
    }
}

fn flag(name: &str) -> anyhow::Result<bool> {
    match env::var(name) {
        Err(env::VarError::NotPresent) => Ok(false),
        Ok(value) if value == "true" => Ok(true),
        Ok(value) if value == "false" => Ok(false),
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

fn required(name: &str) -> anyhow::Result<String> {
    required_with(name, &|key| env::var(key).ok())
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
    pub api: String,
    pub ui: String,
}

impl RuntimeConfig {
    pub fn from_env() -> anyhow::Result<Self> {
        let arguments: Vec<_> = env::args().skip(1).collect();
        anyhow::ensure!(
            arguments.is_empty() || arguments == ["--public"] || arguments == ["--local"],
            "Unknown Gateway launch argument"
        );
        let ip: IpAddr = env::var("BIND_HOST")
            .unwrap_or_else(|_| "127.0.0.1".into())
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid BIND_HOST"))?;
        let mode = configured_mode(
            flag("RUST_GATEWAY_SHADOW_ONLY")?,
            arguments == ["--local"],
            arguments == ["--public"],
            ip,
            env::var("VALKEY_PASSWORD").is_ok_and(|v| !v.trim().is_empty()),
            env::var("OIDC_ISSUER_URL").is_ok_and(|v| !v.trim().is_empty()),
        )?;
        if mode != GatewayMode::LocalShadow {
            anyhow::ensure!(
                env::var_os("GATEWAY_SHADOW_TARGETS_JSON").is_none(),
                "Deployed Gateway forbids shadow fixture target overrides"
            );
        }
        let port: u16 = env::var("PORT")
            .unwrap_or_else(|_| "18082".into())
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid PORT"))?;
        anyhow::ensure!(port != 0, "Invalid PORT");
        let config = Self {
            mode,
            ip,
            port,
            node: required("BRIAREUS_NODE_ID")?,
            api: required("CONTROL_PANEL_URL")?,
            ui: required("CONTROL_PANEL_UI_URL")?,
        };
        config.validate_deployed(|key| env::var(key).ok())?;
        Ok(config)
    }

    fn validate_deployed(&self, read: impl Fn(&str) -> Option<String>) -> anyhow::Result<()> {
        if self.mode == GatewayMode::LocalShadow {
            return Ok(());
        }
        // Reuse the registered public PKCE client and existing provisioning token.
        // Only introspection requires the independent confidential resource client.
        for key in [
            "OIDC_ISSUER_URL",
            "OIDC_AUDIENCE",
            "OIDC_CLIENT_ID",
            "OIDC_PROVISIONING_TOKEN",
            "BRIAREUS_SERVICE_TOKEN",
            "VALKEY_PASSWORD",
            "DEPLOYMENT_ENVIRONMENT",
        ] {
            required_with(key, &read)?;
        }
        let panel_id = required_with("OIDC_CLIENT_ID", &read)?;
        let audience = required_with("OIDC_AUDIENCE", &read)?;
        anyhow::ensure!(
            panel_id != audience,
            "Public client and audience must be distinct"
        );
        if read("OIDC_TOKEN_VERIFICATION").as_deref() == Some("introspection") {
            let resource_id = required_with("MACHINE_OAUTH_CLIENT_ID", &read)?;
            required_with("MACHINE_OAUTH_CLIENT_SECRET", &read)?;
            anyhow::ensure!(
                resource_id != panel_id && resource_id != audience,
                "Resource client and public client/audience must be distinct"
            );
        }
        let origin = read("SERVICE_URL_GATEWAY")
            .or_else(|| read("MCP_PUBLIC_BASE_URL"))
            .ok_or_else(|| anyhow::anyhow!("Public origin required"))?;
        crate::auth::canonical_public_origin(&origin)?;
        if self.mode == GatewayMode::LocalContainer {
            let url = url::Url::parse(&origin)?;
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
            // DEPLOYMENT_ENVIRONMENT is a deployment/discovery namespace,
            // not a security classification. Preserve named node environments.
            // DiscoveryReader owns validation of the namespace segment.
            anyhow::ensure!(
                external_https(&origin)
                    && external_https(&required_with("OIDC_ISSUER_URL", &read)?),
                "Public Gateway requires HTTPS public origin and issuer"
            );
            anyhow::ensure!(
                self.api == "http://control-panel-api:8000"
                    && self.ui == "http://control-panel-ui:8080",
                "Public Gateway requires canonical private Control Panel endpoints"
            );
            anyhow::ensure!(
                required_with("VALKEY_URL", &read)? == "redis://valkey:6379/0",
                "Public Gateway requires canonical private Valkey endpoint"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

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
                            (1, a, _, _) if a == local => Some(GatewayMode::LocalShadow),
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

    #[test]
    fn public_mode_preserves_existing_named_deployment_environments() {
        let config = RuntimeConfig {
            mode: GatewayMode::Public,
            ip: Ipv4Addr::UNSPECIFIED.into(),
            port: 8000,
            node: "fixture-node".into(),
            api: "http://control-panel-api:8000".into(),
            ui: "http://control-panel-ui:8080".into(),
        };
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
            assert!(config.validate_deployed(|key| read(key, label)).is_ok());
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
            assert!(config.validate_deployed(|key| read(key, label)).is_err());
        }
        assert!(
            config
                .validate_deployed(|key| {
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
    fn deployed_machine_credentials_are_independent_and_have_no_legacy_alias() {
        let config = RuntimeConfig {
            mode: GatewayMode::Public,
            ip: Ipv4Addr::UNSPECIFIED.into(),
            port: 8000,
            node: "fixture-node".into(),
            api: "http://control-panel-api:8000".into(),
            ui: "http://control-panel-ui:8080".into(),
        };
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
        assert!(
            config
                .validate_deployed(|key| env.get(key).map(|s| s.to_string()))
                .is_ok()
        );

        env.insert("OIDC_TOKEN_VERIFICATION", "introspection");
        env.insert("OIDC_INTROSPECTION_CLIENT_ID", "legacy-resource");
        env.insert(
            "OIDC_INTROSPECTION_CLIENT_SECRET",
            "synthetic-legacy-secret",
        );
        let validate = |env: &std::collections::HashMap<&str, &str>| {
            config.validate_deployed(|key| env.get(key).map(|s| s.to_string()))
        };
        assert!(
            validate(&env)
                .unwrap_err()
                .to_string()
                .contains("MACHINE_OAUTH_CLIENT_ID")
        );
        env.insert("MACHINE_OAUTH_CLIENT_ID", "synthetic-machine");
        assert!(
            validate(&env)
                .unwrap_err()
                .to_string()
                .contains("MACHINE_OAUTH_CLIENT_SECRET")
        );
        env.insert("MACHINE_OAUTH_CLIENT_SECRET", "synthetic-machine-secret");
        assert!(validate(&env).is_ok());

        env.insert("MACHINE_OAUTH_CLIENT_ID", "synthetic-public");
        assert!(validate(&env).is_err());
        env.insert("MACHINE_OAUTH_CLIENT_ID", "synthetic-project");
        assert!(validate(&env).is_err());
        env.insert("MACHINE_OAUTH_CLIENT_ID", "synthetic-machine");
        env.remove("OIDC_CLIENT_ID");
        env.insert("OIDC_PANEL_CLIENT_ID", "synthetic-public");
        assert!(
            validate(&env)
                .unwrap_err()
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
