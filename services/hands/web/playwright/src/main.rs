use anyhow::{Result, ensure};
use briareus_hand_core::{
    DiscoveryConfig, DiscoveryRegistry, ServiceIdentity, Telemetry, TelemetryConfig,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_playwright::{
    administration,
    browser::Browser,
    external::{External, PolicyClient},
    mcp::Hand,
    operator,
    session_policy::Store,
    sessions::Sessions,
    settings::Settings,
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
    let panel = read("CONTROL_PANEL_URL", "http://control-panel-api:8000");
    let token = read("BRIAREUS_SERVICE_TOKEN", "");
    ensure!(!token.is_empty(), "BRIAREUS_SERVICE_TOKEN is required");
    let external = External::new(PolicyClient::new(&panel, token.clone())?);
    // Managed sessions are an opt-in rollout. Existing Internal/legacy External
    // must keep serving when the independent policy database is not configured.
    let sessions = if flag("PLAYWRIGHT_MANAGED_SESSIONS_ENABLED", false)? {
        Some(Sessions::new(Store::from_env().await?))
    } else {
        None
    };
    let management = sessions
        .as_ref()
        .map(|sessions| {
            administration::router(sessions.clone(), browser.settings().clone(), &token)
        })
        .transpose()?;
    let config = TelemetryConfig {
        endpoint: read("OTEL_ENDPOINT", ""),
        bearer_token: read("OTEL_BEARER_TOKEN", ""),
        environment: environment.clone(),
        service_name: read("OTEL_SERVICE_NAME", "briareus-playwright"),
        scope: "playwright".into(),
        namespace: read("OTEL_NAMESPACE", "briareus"),
        metric_interval: Duration::from_millis(number(
            "OTEL_METRIC_EXPORT_INTERVAL_MS",
            30000,
            1,
            u64::MAX,
        )?),
    };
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
            external: external.clone(),
            sessions: sessions.clone(),
            telemetry: telemetry.clone(),
        },
        identity,
        environment,
        settings,
    )
    .merge(operator::router(browser.clone(), token));
    let app = if let Some(management) = management {
        app.merge(management)
    } else {
        app
    };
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
    let reaper = tokio::spawn({
        let browser = browser.clone();
        let external = external.clone();
        async move {
            loop {
                tokio::time::sleep(browser.settings().idle_cleanup_interval).await;
                // Existing idle policy: no new scheduler, browser process
                // remains independent and failures never trigger a restart.
                if browser.cleanup_idle().await.is_err() {
                    eprintln!("Playwright idle cleanup failed");
                }
                external.reap().await;
            }
        }
    });
    let server = axum::serve(listener, app).with_graceful_shutdown(shutdown_signal());
    let result = server.await;
    reaper.abort();
    let _ = reaper.await;
    browser.shutdown().await;
    let _ = external.disconnect().await;
    let _ = stop.send(true);
    if let Some(registration) = registration {
        let _ = registration.await;
    }
    let _ = tokio::task::spawn_blocking(move || telemetry.shutdown()).await;
    result?;
    Ok(())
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
