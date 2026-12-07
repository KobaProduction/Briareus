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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = Config::from_env()?;
    let backend = Backend::new(config.engine);
    backend
        .tools()
        .await
        .map_err(|_| anyhow::anyhow!("Independent radare2 engine is not ready"))?;
    let telemetry =
        tokio::task::spawn_blocking(move || Telemetry::start(config.telemetry)).await??;
    let handler = Radare2 {
        backend: backend.clone(),
        telemetry: telemetry.clone(),
    };
    let otel_enabled = telemetry.enabled();
    let app = private_mcp_router(
        handler,
        config.identity.clone(),
        config.discovery.environment.clone(),
        config.private_http,
    )
    .route(
        "/health/observability",
        get(move || async move {
            axum::Json(serde_json::json!({"otel_enabled": otel_enabled, "audit_owner": "gateway", "enabled": false, "queued_events": 0, "accepted_events": 0, "accepted_batches": 0, "failed_batches": 0, "dropped_events": 0}))
        }),
    );
    let discovery = DiscoveryRegistry::new(
        config.discovery,
        &config.identity,
        &Uuid::new_v4().simple().to_string(),
    )?;
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    let (stop, receiver) = watch::channel(false);
    let registration = if let Some(discovery) = discovery {
        discovery.announce().await?;
        Some(Arc::new(discovery).launch(receiver))
    } else {
        None
    };
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await;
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
