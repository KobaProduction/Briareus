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

#[tokio::main]
async fn main() -> Result<()> {
    let browser = Browser::new(Settings::from_env()?)?;
    let environment = read("DEPLOYMENT_ENVIRONMENT", "");
    let token = read("BRIAREUS_SERVICE_TOKEN", "");
    ensure!(!token.is_empty(), "BRIAREUS_SERVICE_TOKEN is required");
    // Account and session permissions live in the Hand-owned PostgreSQL.
    // Existing Valkey records only upstream connection attempts, not grants.
    let store = Store::from_env().await?;
    let runtime = ValkeyState::from_env()?;
    let sessions = Sessions::new(store).with_runtime(runtime);
    let management = administration::router(sessions.clone(), browser.settings().clone(), &token)?;
    let config = telemetry_config(&environment)?;
    let telemetry = tokio::task::spawn_blocking(move || Telemetry::start(config)).await??;
    let identity = ServiceIdentity::new("playwright", "Playwright", "web")?;
    let discovery = DiscoveryRegistry::new(
        DiscoveryConfig {
            enabled: flag("RUST_MCP_DISCOVERY_ENABLED", false)?,
            valkey_url: read("VALKEY_URL", "redis://valkey:6379/0"),
            username: read("VALKEY_USERNAME", "default"),
            password: read("VALKEY_PASSWORD", ""),
            namespace: read("VALKEY_NAMESPACE", "briareus:v1"),
            environment: environment.clone(),
        },
        &identity,
        &Uuid::new_v4().simple().to_string(),
    )?;
    let settings = PrivateMcpSettings::from_csv(
        env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    );
    let app = private_mcp_router(
        Hand {
            browser: browser.clone(),
            sessions: Some(sessions.clone()),
            telemetry: telemetry.clone(),
        },
        identity,
        environment,
        settings,
    )
    .merge(operator::router(browser.clone(), token))
    .merge(management);
    let listen: SocketAddr = format!(
        "{}:{}",
        read("BIND_HOST", "127.0.0.1"),
        number("PORT", 8000, 1, 65535)?
    )
    .parse()?;
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let (stop, receiver) = watch::channel(false);
    let registration = if let Some(discovery) = discovery {
        discovery.announce().await?;
        Some(Arc::new(discovery).launch(receiver))
    } else {
        None
    };
    let (reaper, lease_reaper) = spawn_reapers(&browser, &sessions);
    let server = axum::serve(listener, app).with_graceful_shutdown(shutdown_signal());
    let result = server.await;
    reaper.abort();
    lease_reaper.abort();
    let _ = tokio::join!(reaper, lease_reaper);
    browser.shutdown().await;
    let _ = stop.send(true);
    if let Some(registration) = registration {
        let _ = registration.await;
    }
    let _ = tokio::task::spawn_blocking(move || telemetry.shutdown()).await;
    result?;
    Ok(())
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

/// Reuse the existing cleanup cadence while keeping internal tab and
/// external lease lifetimes independent.
fn spawn_reapers(
    browser: &Browser,
    sessions: &Sessions,
) -> (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
    let reaper = tokio::spawn({
        let browser = browser.clone();
        async move {
            loop {
                tokio::time::sleep(browser.settings().idle_cleanup_interval).await;
                // Existing idle policy: no new scheduler, browser process
                // remains independent and failures never trigger a restart.
                if browser.cleanup_idle().await.is_err() {
                    eprintln!("Playwright idle cleanup failed");
                }
            }
        }
    });
    // External managed leases share the existing browser cleanup tick, but
    // use their own PostgreSQL-owned duration and browser-side group release.
    let lease_reaper = tokio::spawn({
        let sessions = sessions.clone();
        let interval = browser.settings().idle_cleanup_interval;
        async move {
            loop {
                tokio::time::sleep(interval).await;
                if sessions.reap_idle().await.is_err() {
                    eprintln!("Playwright managed-session idle check failed");
                }
            }
        }
    });
    (reaper, lease_reaper)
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
