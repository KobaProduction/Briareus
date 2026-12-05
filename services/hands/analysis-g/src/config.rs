//! One composition-level reader for the existing V1 process configuration.
use std::{env, net::SocketAddr, time::Duration};

use anyhow::{Context, ensure};
use briareus_hand_core::{AuditReporterConfig, DiscoveryConfig, ServiceIdentity, TelemetryConfig};
use briareus_mcp_runtime::PrivateMcpSettings;

pub struct Config {
    pub worker_urls: Vec<String>,
    pub exclusive_workers: bool,
    pub allow_scripts: bool,
    pub engine_token: String,
    pub trusted_hosts: Vec<String>,
    pub panel_url: String,
    pub service_token: String,
    pub audit: AuditReporterConfig,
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

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let identity = briareus_service_catalog::builtin_services()?
            .into_iter()
            .find(|service| service.id == "analysis-g")
            .context("Analyzer-G is absent from the V1 catalog")?;
        let environment = value("DEPLOYMENT_ENVIRONMENT", "");
        let service_token = value("BRIAREUS_SERVICE_TOKEN", "");
        let audit = AuditReporterConfig {
            enabled: enabled("RUST_MCP_AUDIT_ENABLED", !service_token.is_empty())?,
            queue_capacity: value("RUST_MCP_AUDIT_QUEUE_ENTRIES", "64").parse()?,
        }
        .validate()?;
        ensure!(
            !audit.enabled || !service_token.is_empty(),
            "BRIAREUS_SERVICE_TOKEN is required"
        );
        let mut private_http = PrivateMcpSettings::from_csv(
            env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
            env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
        );
        // Preserve the internal alias automatically allowed by the Python Hand.
        private_http
            .allowed_hosts
            .push(format!("{}-mcp-hand:*", identity.id));
        Ok(Self {
            worker_urls: csv("GHIDRA_MCP_WORKER_URLS"),
            exclusive_workers: enabled("GHIDRA_MCP_EXCLUSIVE_WORKERS", false)?,
            allow_scripts: enabled("ANALYZER_G_ALLOW_SCRIPTS", false)?,
            engine_token: value("GHIDRA_MCP_AUTH_TOKEN", ""),
            trusted_hosts: csv("GHIDRA_MCP_TRUSTED_HOSTS"),
            panel_url: value("CONTROL_PANEL_URL", "http://control-panel-api:8000"),
            service_token,
            audit,
            telemetry: TelemetryConfig {
                endpoint: value("OTEL_ENDPOINT", ""),
                bearer_token: value("OTEL_BEARER_TOKEN", ""),
                environment: environment.clone(),
                service_name: value("OTEL_SERVICE_NAME", "briareus-analysis-g"),
                scope: "analysis-g".into(),
                namespace: value("OTEL_NAMESPACE", "briareus"),
                metric_interval: Duration::from_millis(
                    value("OTEL_METRIC_EXPORT_INTERVAL_MS", "30000").parse()?,
                ),
            },
            discovery: DiscoveryConfig {
                enabled: enabled("RUST_MCP_DISCOVERY_ENABLED", !environment.is_empty())?,
                valkey_url: value("VALKEY_URL", "redis://valkey:6379/0"),
                username: value("VALKEY_USERNAME", "default"),
                password: value("VALKEY_PASSWORD", ""),
                namespace: value("VALKEY_NAMESPACE", "briareus:v1"),
                environment,
            },
            identity,
            private_http,
            listen: SocketAddr::new(
                value("BIND_HOST", "127.0.0.1").parse()?,
                value("PORT", "8000").parse()?,
            ),
        })
    }
}
