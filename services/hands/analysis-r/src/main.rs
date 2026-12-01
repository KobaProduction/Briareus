//! Analyzer-R composition root; Gateway remains the public authorization owner.
mod backend;
mod config;
mod mcp;
mod project;

use std::{sync::Arc, time::Duration};

use axum::routing::get;
use briareus_hand_core::{AuditReporter, DiscoveryRegistry, Telemetry};
use briareus_mcp_runtime::private_mcp_router;
use tokio::sync::watch;
use uuid::Uuid;

use crate::{backend::Backend, config::Config, mcp::Analyzer};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if let Some(command) = arguments.first() {
        anyhow::ensure!(command == "project", "unsupported command");
        return project::run(&arguments[1..]);
    }

    let config = Config::from_env()?;
    let backend = Backend::new(config.backend_url)?;
    let audit = AuditReporter::start(&config.panel_url, &config.service_token, config.audit)?;
    let telemetry =
        tokio::task::spawn_blocking(move || Telemetry::start(config.telemetry)).await??;
    let handler = Analyzer {
        backend: backend.clone(),
        audit: audit.clone(),
        telemetry: telemetry.clone(),
    };
    let audit_status = audit.clone();
    let otel_enabled = telemetry.enabled();
    let app = private_mcp_router(
        handler,
        config.identity.clone(),
        config.discovery.environment.clone(),
        config.private_http,
    )
    .route(
        "/health/observability",
        get(move || {
            let audit = audit_status.clone();
            async move {
                let mut status =
                    serde_json::to_value(audit.status()).expect("audit status is serializable");
                status["otel_enabled"] = serde_json::json!(otel_enabled);
                axum::Json(status)
            }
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
    backend.close().await;
    if !audit.flush(Duration::from_secs(3)).await {
        eprintln!("Analyzer-R audit shutdown flush incomplete");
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
