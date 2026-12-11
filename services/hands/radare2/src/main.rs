//! radare2 composition root; Gateway remains the public authorization owner.
mod config;

use std::sync::Arc;

use axum::routing::get;
use briareus_hand_core::{DiscoveryRegistry, Telemetry};
use briareus_mcp_runtime::private_mcp_router;
use tokio::sync::watch;
use uuid::Uuid;

use crate::config::Config;
use briareus_radare2::{backend::Backend, mcp::Radare2};

fn app(config: &Config, handler: Radare2, otel_enabled: bool) -> axum::Router {
    private_mcp_router(
        handler,
        config.identity.clone(),
        config.discovery.environment.clone(),
        config.private_http.clone(),
    )
    .route(
        "/health/observability",
        get(move || async move {
            axum::Json(serde_json::json!({"otel_enabled": otel_enabled,
            "audit_owner": "gateway", "enabled": false, "queued_events": 0,
            "accepted_events": 0, "accepted_batches": 0,
            "failed_batches": 0, "dropped_events": 0}))
        }),
    )
}

async fn register(
    config: &Config,
    receiver: watch::Receiver<bool>,
) -> anyhow::Result<Option<tokio::task::JoinHandle<()>>> {
    let discovery = DiscoveryRegistry::new(
        config.discovery.clone(),
        &config.identity,
        &Uuid::new_v4().simple().to_string(),
    )?;
    let Some(discovery) = discovery else {
        return Ok(None);
    };
    discovery.announce().await?;
    Ok(Some(Arc::new(discovery).launch(receiver)))
}

async fn stop(
    sender: watch::Sender<bool>,
    registration: Option<tokio::task::JoinHandle<()>>,
    telemetry: Telemetry,
) {
    let _ = sender.send(true);
    if let Some(registration) = registration {
        let _ = registration.await;
    }
    let _ = tokio::task::spawn_blocking(move || telemetry.shutdown()).await;
}

async fn serve(config: Config, backend: Backend, telemetry: Telemetry) -> anyhow::Result<()> {
    let handler = Radare2 {
        backend,
        telemetry: telemetry.clone(),
    };
    let app = app(&config, handler, telemetry.enabled());
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    let (sender, receiver) = watch::channel(false);
    let registration = register(&config, receiver).await?;
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await;
    stop(sender, registration, telemetry).await;
    result?;
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = Config::from_env()?;
    let backend = Backend::new(config.engine.clone());
    backend
        .tools()
        .await
        .map_err(|_| anyhow::anyhow!("Independent radare2 engine is not ready"))?;
    let telemetry_config = config.telemetry.clone();
    let telemetry =
        tokio::task::spawn_blocking(move || Telemetry::start(telemetry_config)).await??;
    serve(config, backend, telemetry).await
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        if let Ok(mut term) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = term.recv() => {},
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
