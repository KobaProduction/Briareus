//! One composition-level reader for the existing V1 process configuration.
use std::{env, net::SocketAddr, time::Duration};

use briareus_hand_core::{DiscoveryConfig, ServiceIdentity, TelemetryConfig};
use briareus_mcp_runtime::PrivateMcpSettings;

pub struct Config {
    pub worker_urls: Vec<String>,
    pub exclusive_workers: bool,
    pub allow_scripts: bool,
    pub engine_token: String,
    pub trusted_hosts: Vec<String>,
    pub service_token: String,
    pub telemetry: TelemetryConfig,

    pub identity: ServiceIdentity,
    pub private_http: PrivateMcpSettings,
    pub listen: SocketAddr,
    pub discovery: DiscoveryConfig,
}

fn value(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.into())
}

fn enabled(name: &str, default: bool) -> anyhow::Result<bool> {
    match env::var(name).as_deref() {
        Ok("true" | "1") => Ok(true),
        Ok("false" | "0") => Ok(false),
        Err(env::VarError::NotPresent) => Ok(default),
        _ => anyhow::bail!("invalid boolean configuration: {name}"),
    }
}

fn csv(name: &str) -> Vec<String> {
    value(name, "")
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .collect()
}

// Preserve compatibility with Coolify variables saved before the provider rename.
// Only the exact retired DNS host is migrated; unrelated origins are unchanged.
fn provider_host(value: String) -> String {
    if value == "ghidra-engine" {
        return "ghidra-provider".into();
    }
    for scheme in ["http://", "https://"] {
        if let Some(rest) = value.strip_prefix(&format!("{scheme}ghidra-engine:")) {
            return format!("{scheme}ghidra-provider:{rest}");
        }
    }
    value
}

fn provider_csv(name: &str) -> Vec<String> {
    csv(name).into_iter().map(provider_host).collect()
}

fn selected_identity() -> anyhow::Result<ServiceIdentity> {
    Ok(briareus_hand_core::ServiceIdentity::new(
        "ghidra", "Ghidra", "analysis",
    )?)
}

fn private_http(identity: &ServiceIdentity) -> PrivateMcpSettings {
    let mut settings = PrivateMcpSettings::from_csv(
        env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    );
    // The internal Hand alias remains an explicitly scoped transport host.
    settings
        .allowed_hosts
        .push(format!("{}-mcp-hand:*", identity.id));
    settings
}

fn telemetry(environment: &str) -> anyhow::Result<TelemetryConfig> {
    Ok(TelemetryConfig {
        endpoint: value("OTEL_ENDPOINT", ""),
        bearer_token: value("OTEL_BEARER_TOKEN", ""),
        environment: environment.into(),
        service_name: value("OTEL_SERVICE_NAME", "briareus-ghidra"),
        scope: "ghidra".into(),
        namespace: value("OTEL_NAMESPACE", "briareus"),
        metric_interval: Duration::from_millis(
            value("OTEL_METRIC_EXPORT_INTERVAL_MS", "30000").parse()?,
        ),
    })
}

fn discovery(environment: String) -> anyhow::Result<DiscoveryConfig> {
    Ok(DiscoveryConfig {
        enabled: enabled("RUST_MCP_DISCOVERY_ENABLED", !environment.is_empty())?,
        valkey_url: value("VALKEY_URL", "redis://valkey:6379/0"),
        username: value("VALKEY_USERNAME", "default"),
        password: value("VALKEY_PASSWORD", ""),
        namespace: value("VALKEY_NAMESPACE", "briareus:v1"),
        environment,
    })
}

fn listen_address() -> anyhow::Result<SocketAddr> {
    Ok(SocketAddr::new(
        value("BIND_HOST", "127.0.0.1").parse()?,
        value("PORT", "8000").parse()?,
    ))
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let identity = selected_identity()?;
        let environment = value("DEPLOYMENT_ENVIRONMENT", "");
        Ok(Self {
            worker_urls: provider_csv("GHIDRA_MCP_WORKER_URLS"),
            exclusive_workers: enabled("GHIDRA_MCP_EXCLUSIVE_WORKERS", false)?,
            allow_scripts: enabled("GHIDRA_MCP_ALLOW_SCRIPTS", false)?,
            engine_token: value("GHIDRA_MCP_AUTH_TOKEN", ""),
            trusted_hosts: provider_csv("GHIDRA_MCP_TRUSTED_HOSTS"),
            service_token: value("BRIAREUS_SERVICE_TOKEN", ""),
            telemetry: telemetry(&environment)?,
            discovery: discovery(environment)?,
            private_http: private_http(&identity),
            identity,
            listen: listen_address()?,
        })
    }
}

#[cfg(test)]
mod provider_name_tests {
    use super::provider_host;

    #[test]
    fn legacy_ghidra_dns_is_normalized_without_rewriting_other_origins() {
        assert_eq!(provider_host("ghidra-engine".into()), "ghidra-provider");
        assert_eq!(
            provider_host("http://ghidra-engine:8089".into()),
            "http://ghidra-provider:8089"
        );
        assert_eq!(
            provider_host("https://ghidra-engine:8090".into()),
            "https://ghidra-provider:8090"
        );
        assert_eq!(
            provider_host("http://example.test:8089".into()),
            "http://example.test:8089"
        );
    }
}
