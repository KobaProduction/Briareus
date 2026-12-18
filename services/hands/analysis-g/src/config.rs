//! One composition-level reader for the existing V1 process configuration.
use std::{env, net::SocketAddr, time::Duration};

use crate::vocabulary::VocabularyMode;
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
    pub vocabulary: VocabularyMode,
    pub service_token: String,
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

fn analyzer_identity() -> anyhow::Result<ServiceIdentity> {
    briareus_service_catalog::builtin_services()?
        .into_iter()
        .find(|service| service.id == "analysis-g")
        .context("Analyzer-G is absent from the V1 catalog")
}

fn private_http_settings(identity: &ServiceIdentity) -> PrivateMcpSettings {
    let mut settings = PrivateMcpSettings::from_csv(
        env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    );
    // Retain the Hand's internal alias in addition to operator-configured hosts.
    settings
        .allowed_hosts
        .push(format!("{}-mcp-hand:*", identity.id));
    settings
}

fn telemetry_settings(environment: &str) -> anyhow::Result<TelemetryConfig> {
    Ok(TelemetryConfig {
        endpoint: value("OTEL_ENDPOINT", ""),
        bearer_token: value("OTEL_BEARER_TOKEN", ""),
        environment: environment.to_owned(),
        service_name: value("OTEL_SERVICE_NAME", "briareus-analysis-g"),
        scope: "analysis-g".into(),
        namespace: value("OTEL_NAMESPACE", "briareus"),
        metric_interval: Duration::from_millis(
            value("OTEL_METRIC_EXPORT_INTERVAL_MS", "30000").parse()?,
        ),
    })
}

fn discovery_settings(environment: String) -> anyhow::Result<DiscoveryConfig> {
    Ok(DiscoveryConfig {
        enabled: enabled("RUST_MCP_DISCOVERY_ENABLED", !environment.is_empty())?,
        valkey_url: value("VALKEY_URL", "redis://valkey:6379/0"),
        username: value("VALKEY_USERNAME", "default"),
        password: value("VALKEY_PASSWORD", ""),
        namespace: value("VALKEY_NAMESPACE", "briareus:v1"),
        environment,
    })
}

fn listener_address() -> anyhow::Result<SocketAddr> {
    Ok(SocketAddr::new(
        value("BIND_HOST", "127.0.0.1").parse()?,
        value("PORT", "8000").parse()?,
    ))
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let identity = analyzer_identity()?;
        let environment = value("DEPLOYMENT_ENVIRONMENT", "");
        Ok(Self {
            backend_url: value("GHIDRA_MCP_URL", "http://ghidra-mcp-hand:8000/mcp"),
            telemetry: telemetry_settings(&environment)?,
            discovery: discovery_settings(environment)?,
            private_http: private_http_settings(&identity),
            identity,
            listen: listener_address()?,
            vocabulary: VocabularyMode::from_setting(&value("ANALYZER_G_VOCABULARY", "command"))
                .map_err(|error| anyhow::anyhow!(error))?,
            service_token: value("BRIAREUS_SERVICE_TOKEN", ""),
        })
    }
}
