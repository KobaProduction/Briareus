//! Shared composition of the existing private MCP runtime.
//! Local mode is loopback-only; explicit private deployment mode uses the
//! canonical node endpoints and never provides public OAuth authority.
use std::{
    env,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use briareus_hand_core::{
    AccountDirectory, DiscoveryConfig, DiscoveryRegistry, HandError, ResolvedAccount, Telemetry,
    TelemetryConfig,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_owner_accounts::{Owner, OwnerStore, owner_accounts_router};
use serde_json::{Value, json};

use crate::{
    application::{SourceControl, SourceControlProvider},
    mcp::SourceControlMcp,
    policy::PolicyClient,
};

type RuntimeResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Only explicit loopback --local mode may run without configured accounts.
/// It has no credentials, no Panel callback, and no authority to read/write
/// provider resources. Private/production startup always requires OwnerStore.
#[derive(Clone)]
enum AccountSource {
    Owner(OwnerStore),
    EmptyLocal(&'static str),
}
impl AccountDirectory for AccountSource {
    fn provider(&self) -> &str {
        match self {
            Self::Owner(owner) => owner.provider(),
            Self::EmptyLocal(provider) => provider,
        }
    }
    async fn sources(&self) -> Result<Value, HandError> {
        match self {
            Self::Owner(owner) => owner.sources().await,
            Self::EmptyLocal(_) => Ok(json!({"accounts":[],"count":0})),
        }
    }
    async fn resolve(&self, selector: &str) -> Result<ResolvedAccount, HandError> {
        match self {
            Self::Owner(owner) => AccountDirectory::resolve(owner, selector).await,
            Self::EmptyLocal(_) => Err(HandError::AccountUnavailable),
        }
    }
}

fn value(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.into())
}
pub fn csv(name: &str, default: &str) -> Vec<String> {
    value(name, default)
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}
pub fn boolean(name: &str, default: bool) -> Result<bool, HandError> {
    match env::var(name).as_deref() {
        Ok("true" | "1") => Ok(true),
        Ok("false" | "0") => Ok(false),
        Err(env::VarError::NotPresent) => Ok(default),
        _ => Err(HandError::Configuration),
    }
}

fn is_loopback_url(url: &str) -> bool {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Local,
    Private,
}
impl Mode {
    pub fn from_args() -> Result<Self, HandError> {
        let args: Vec<_> = env::args().skip(1).collect();
        match args.as_slice() {
            [] => Ok(Self::Local),
            [arg] if arg == "--local" => Ok(Self::Local),
            [arg] if arg == "--private" => Ok(Self::Private),
            _ => Err(HandError::Configuration),
        }
    }
}

pub async fn run<P: SourceControlProvider + 'static>(provider: P, mode: Mode) -> RuntimeResult<()> {
    let id = provider.provider().id();
    let private = mode == Mode::Private;
    let bind: IpAddr = value("BIND_HOST", if private { "0.0.0.0" } else { "127.0.0.1" }).parse()?;
    let port: u16 = value("PORT", "8000").parse()?;
    let url = value(
        "CONTROL_PANEL_URL",
        if private {
            "http://control-panel-api:8000"
        } else {
            "http://127.0.0.1:8000"
        },
    );
    let discovery_enabled = boolean("RUST_MCP_DISCOVERY_ENABLED", private)?;
    let valkey_url = value(
        "VALKEY_URL",
        if private {
            "redis://valkey:6379/0"
        } else {
            "redis://127.0.0.1:6379/0"
        },
    );
    if private {
        if !bind.is_unspecified()
            || port != 8000
            || valkey_url != "redis://valkey:6379/0"
            || !discovery_enabled
            || env::var("DEPLOYMENT_ENVIRONMENT")
                .ok()
                .is_none_or(|v| v.is_empty())
        {
            return Err(HandError::Configuration.into());
        }
    } else if !bind.is_loopback()
        || !is_loopback_url(&url)
        || (discovery_enabled && !is_loopback_url(&valkey_url))
    {
        return Err(HandError::Invalid("local loopback validation only".into()).into());
    }
    let service_token = value("BRIAREUS_SERVICE_TOKEN", "");
    let owner = match id {
        "github" => Owner::Github,
        "gitlab" => Owner::Gitlab,
        _ => return Err(HandError::Configuration.into()),
    };
    let (directory, owner_management) = if private {
        let directory = OwnerStore::from_env(owner).await?;
        let management = owner_accounts_router(directory.clone(), &service_token)?;
        (AccountSource::Owner(directory), Some(management))
    } else {
        // Loopback-only test/local startup has zero configured accounts.
        // Never allow this mode on the private production listener.
        (AccountSource::EmptyLocal(owner.provider()), None)
    };
    let policy = match &directory {
        AccountSource::Owner(owner) => PolicyClient::from_owner(owner.clone()),
        AccountSource::EmptyLocal(_) => PolicyClient::new(&url, &service_token)?,
    };
    let identity = briareus_service_catalog::builtin_services()?
        .into_iter()
        .find(|service| service.id == id)
        .ok_or(HandError::Configuration)?;
    let environment = value("DEPLOYMENT_ENVIRONMENT", "local");
    let endpoint = value("OTEL_ENDPOINT", "");
    if !private && !endpoint.is_empty() && !is_loopback_url(&endpoint) {
        return Err(HandError::Invalid(
            "local acceptance requires a loopback OTLP collector".into(),
        )
        .into());
    }
    let discovery = DiscoveryRegistry::new(
        DiscoveryConfig {
            enabled: discovery_enabled,
            valkey_url,
            username: value("VALKEY_USERNAME", "default"),
            password: value("VALKEY_PASSWORD", ""),
            namespace: value("VALKEY_NAMESPACE", "briareus:v1"),
            environment: environment.clone(),
        },
        &identity,
        &uuid::Uuid::new_v4().simple().to_string(),
    )?;
    let listener = tokio::net::TcpListener::bind(SocketAddr::new(bind, port)).await?;
    let config = TelemetryConfig {
        endpoint,
        bearer_token: value("OTEL_BEARER_TOKEN", ""),
        environment: environment.clone(),
        service_name: value("OTEL_SERVICE_NAME", &format!("briareus-{id}")),
        scope: id.into(),
        namespace: value("OTEL_NAMESPACE", "briareus"),
        metric_interval: Duration::from_millis(
            value("OTEL_METRIC_EXPORT_INTERVAL_MS", "30000").parse()?,
        ),
    };
    let telemetry = tokio::task::spawn_blocking(move || Telemetry::start(config)).await??;
    let handler =
        SourceControlMcp::new(SourceControl::new(directory, provider)?, telemetry.clone())
            .with_policy(policy);
    let settings = if private {
        let alias = format!("{id}-mcp-hand");
        PrivateMcpSettings::from_csv(
            Some(&format!("{alias}:*,localhost:*,127.0.0.1:*")),
            Some(&format!(
                "http://{alias}:*,http://localhost:*,http://127.0.0.1:*"
            )),
        )
    } else {
        PrivateMcpSettings::from_csv(
            env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
            env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
        )
    };
    let router = private_mcp_router(handler, identity, environment, settings);
    let router = match owner_management {
        Some(management) => router.merge(management),
        None => router,
    };
    let (discovery_stop, receiver) = tokio::sync::watch::channel(false);
    let registration = if let Some(discovery) = discovery {
        discovery.announce().await?;
        Some(Arc::new(discovery).launch(receiver))
    } else {
        None
    };
    eprintln!("{id} MCP listening on {}", listener.local_addr()?);
    let result = axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await;
    let _ = discovery_stop.send(true);
    if let Some(registration) = registration {
        let _ = registration.await;
    }
    tokio::task::spawn_blocking(move || telemetry.shutdown()).await?;
    result?;
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = term.recv() => {},
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
