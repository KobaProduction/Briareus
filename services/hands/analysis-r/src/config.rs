//! One composition-level reader for the existing V1 process configuration.
use std::{env, net::SocketAddr, time::Duration};

use anyhow::Context;
use briareus_hand_core::{DiscoveryConfig, ServiceIdentity, TelemetryConfig};
use briareus_mcp_runtime::PrivateMcpSettings;

pub struct Config {
    pub backend_url: String,
    pub telemetry: TelemetryConfig,
    pub discovery: DiscoveryConfig,
    pub identity: ServiceIdentity,
    pub private_http: PrivateMcpSettings,
    pub listen: SocketAddr,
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

impl Config {
    fn identity() -> anyhow::Result<ServiceIdentity> {
        briareus_service_catalog::builtin_services()?
            .into_iter()
            .find(|service| service.id == "analysis-r")
            .context("Analyzer-R is absent from the V1 catalog")
    }

    fn private_http(identity: &ServiceIdentity) -> PrivateMcpSettings {
        let mut settings = PrivateMcpSettings::from_csv(
            env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
            env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
        );
        // Retain the automatically admitted native private service alias.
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
            service_name: value("OTEL_SERVICE_NAME", "briareus-analysis-r"),
            scope: "analysis-r".into(),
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

    pub fn from_env() -> anyhow::Result<Self> {
        let identity = Self::identity()?;
        let environment = value("DEPLOYMENT_ENVIRONMENT", "");
        let private_http = Self::private_http(&identity);
        let telemetry = Self::telemetry(&environment)?;
        let discovery = Self::discovery(environment)?;
        Ok(Self {
            backend_url: value("RADARE2_MCP_URL", "http://radare2-mcp-hand:8000/mcp"),
            telemetry,
            discovery,
            identity,
            private_http,
            listen: SocketAddr::new(
                value("BIND_HOST", "127.0.0.1").parse()?,
                value("PORT", "8000").parse()?,
            ),
        })
    }
}
