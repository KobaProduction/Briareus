use anyhow::{Result, ensure};
use briareus_hand_core::{
    DiscoveryConfig, DiscoveryRegistry, ServiceIdentity, Telemetry, TelemetryConfig,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_playwright::{
    administration, browser::Browser, mcp::Hand, operator, session_policy::Store,
    sessions::Sessions, settings::Settings, valkey_state::ValkeyState,
};
use std::{env, net::SocketAddr, sync::Arc, time::Duration};
use tokio::sync::watch;
use uuid::Uuid;

fn read(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}
fn number(key: &str, default: u64, min: u64, max: u64) -> Result<u64> {
    let n = read(key, &default.to_string())
        .parse::<u64>()
        .map_err(|_| anyhow::anyhow!("invalid {key}"))?;
    ensure!((min..=max).contains(&n), "invalid {key} range");
    Ok(n)
}
fn flag(key: &str, default: bool) -> Result<bool> {
    match read(key, if default { "true" } else { "false" }).as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => anyhow::bail!("invalid {key}"),
    }
}

struct OwnerRuntime {
    browser: Browser,
    sessions: Sessions,
    telemetry: Telemetry,
    token: String,
    environment: String,
    identity: ServiceIdentity,
    discovery: Option<DiscoveryRegistry>,
}

fn discovery_config(environment: &str) -> Result<DiscoveryConfig> {
    Ok(DiscoveryConfig {
        enabled: flag("RUST_MCP_DISCOVERY_ENABLED", false)?,
        valkey_url: read("VALKEY_URL", "redis://valkey:6379/0"),
        username: read("VALKEY_USERNAME", "default"),
        password: read("VALKEY_PASSWORD", ""),
        namespace: read("VALKEY_NAMESPACE", "briareus:v1"),
        environment: environment.into(),
    })
}

fn private_settings() -> PrivateMcpSettings {
    PrivateMcpSettings::from_csv(
        env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    )
}

fn listen_address() -> Result<SocketAddr> {
    Ok(format!(
        "{}:{}",
        read("BIND_HOST", "127.0.0.1"),
        number("PORT", 8000, 1, 65535)?
    )
    .parse()?)
}

async fn start_registration(
    discovery: Option<DiscoveryRegistry>,
    receiver: watch::Receiver<bool>,
) -> Result<Option<tokio::task::JoinHandle<()>>> {
    let Some(discovery) = discovery else {
        return Ok(None);
    };
    discovery.announce().await?;
    Ok(Some(Arc::new(discovery).launch(receiver)))
}

async fn owner_sessions() -> Result<Sessions> {
    let store = Store::from_env().await?;
    let runtime = ValkeyState::from_env()?;
    Ok(Sessions::new(store).with_runtime(runtime))
}

async fn owner_telemetry(environment: &str) -> Result<Telemetry> {
    let config = telemetry_config(environment)?;
    Ok(tokio::task::spawn_blocking(move || Telemetry::start(config)).await??)
}

fn owner_discovery(
    environment: &str,
    identity: &ServiceIdentity,
) -> Result<Option<DiscoveryRegistry>> {
    Ok(DiscoveryRegistry::new(
        discovery_config(environment)?,
        identity,
        &Uuid::new_v4().simple().to_string(),
    )?)
}

impl OwnerRuntime {
    async fn new() -> Result<Self> {
        let browser = Browser::new(Settings::from_env()?)?;
        let environment = read("DEPLOYMENT_ENVIRONMENT", "");
        let token = read("BRIAREUS_SERVICE_TOKEN", "");
        ensure!(!token.is_empty(), "BRIAREUS_SERVICE_TOKEN is required");
        let sessions = owner_sessions().await?;
        let telemetry = owner_telemetry(&environment).await?;
        let identity = ServiceIdentity::new("playwright", "Playwright", "web")?;
        let discovery = owner_discovery(&environment, &identity)?;
        Ok(Self {
            browser,
            sessions,
            telemetry,
            token,
            environment,
            identity,
            discovery,
        })
    }

    fn router(&self) -> Result<axum::Router> {
        let management = administration::router(
            self.sessions.clone(),
            self.browser.settings().clone(),
            &self.token,
        )?;
        Ok(private_mcp_router(
            Hand {
                browser: self.browser.clone(),
                sessions: Some(self.sessions.clone()),
                telemetry: self.telemetry.clone(),
            },
            self.identity.clone(),
            self.environment.clone(),
            private_settings(),
        )
        .merge(operator::router(self.browser.clone(), self.token.clone()))
        .merge(management))
    }

    async fn serve(self) -> Result<()> {
        let app = self.router()?;
        let listener = tokio::net::TcpListener::bind(listen_address()?).await?;
        let (stop, receiver) = watch::channel(false);
        let registration = start_registration(self.discovery, receiver).await?;
        let (reaper, lease_reaper) = spawn_reapers(&self.browser, &self.sessions);
        let server = axum::serve(listener, app).with_graceful_shutdown(shutdown_signal());
        let result = server.await;
        reaper.abort();
        lease_reaper.abort();
        let _ = tokio::join!(reaper, lease_reaper);
        self.browser.shutdown().await;
        let _ = stop.send(true);
        if let Some(registration) = registration {
            let _ = registration.await;
        }
        let _ = tokio::task::spawn_blocking(move || self.telemetry.shutdown()).await;
        result?;
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    OwnerRuntime::new().await?.serve().await
}
fn telemetry_config(environment: &str) -> Result<TelemetryConfig> {
    Ok(TelemetryConfig {
        endpoint: read("OTEL_ENDPOINT", ""),
        bearer_token: read("OTEL_BEARER_TOKEN", ""),
        environment: environment.into(),
        service_name: read("OTEL_SERVICE_NAME", "briareus-playwright"),
        scope: "playwright".into(),
        namespace: read("OTEL_NAMESPACE", "briareus"),
        metric_interval: Duration::from_millis(number(
            "OTEL_METRIC_EXPORT_INTERVAL_MS",
            30000,
            1,
            u64::MAX,
        )?),
    })
}

async fn reap_internal_tabs(browser: Browser) {
    loop {
        tokio::time::sleep(browser.settings().idle_cleanup_interval).await;
        // Never start/restart the browser from the idle owner.
        if browser.cleanup_idle().await.is_err() {
            eprintln!("Playwright idle cleanup failed");
        }
    }
}

async fn reap_external_sessions(sessions: Sessions, interval: Duration) {
    loop {
        tokio::time::sleep(interval).await;
        // Lease authority stays in Hand-owned PostgreSQL.
        if sessions.reap_idle().await.is_err() {
            eprintln!("Playwright managed-session idle check failed");
        }
    }
}

/// Independent cleanup lifetimes with existing browser cadence.
fn spawn_reapers(
    browser: &Browser,
    sessions: &Sessions,
) -> (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
    let internal = tokio::spawn(reap_internal_tabs(browser.clone()));
    let external = tokio::spawn(reap_external_sessions(
        sessions.clone(),
        browser.settings().idle_cleanup_interval,
    ));
    (internal, external)
}
async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
