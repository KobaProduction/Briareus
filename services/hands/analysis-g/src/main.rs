//! Development composition root: not advertised through discovery until parity.
mod config;

use std::time::Duration;

use anyhow::ensure;
use axum::routing::get;
use briareus_analyzer_g::{catalog::Catalog, engine::Engine, mcp::Analyzer, projects::ProjectPool};
use briareus_hand_core::{AuditReporter, Telemetry};
use briareus_mcp_runtime::private_mcp_router;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = config::Config::from_env()?;
    ensure!(
        !config.worker_urls.is_empty(),
        "GHIDRA_MCP_WORKER_URLS is required"
    );
    ensure!(
        config.listen.ip().is_loopback(),
        "Incomplete migration is local-only"
    );
    let engines = config
        .worker_urls
        .iter()
        .map(|url| Engine::new(url, &config.engine_token, &config.trusted_hosts))
        .collect::<Result<Vec<_>, _>>()?;
    let schema = engines[0].schema().await?;
    let catalog = Catalog::from_schema(schema)?;
    // Match advertised descriptor contracts across all workers before routing.
    for engine in &engines[1..] {
        let other = Catalog::from_schema(engine.schema().await?)?;
        ensure!(catalog.same_contract(&other), "Worker catalogs differ");
    }
    let projects = ProjectPool::connect(engines).await?;
    let audit = AuditReporter::start(&config.panel_url, &config.service_token, config.audit)?;
    let telemetry =
        tokio::task::spawn_blocking(move || Telemetry::start(config.telemetry)).await??;
    let handler = Analyzer {
        catalog,
        projects,
        audit: audit.clone(),
        telemetry: telemetry.clone(),
    };
    let app = private_mcp_router(
        handler,
        config.identity,
        config.environment,
        config.private_http,
    )
    .route(
        "/health/observability",
        get({
            let audit = audit.clone();
            let enabled = telemetry.enabled();
            move || {
                let audit = audit.clone();
                async move {
                    let mut status =
                        serde_json::to_value(audit.status()).expect("serializable status");
                    status["otel_enabled"] = serde_json::json!(enabled);
                    axum::Json(status)
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await;
    if !audit.flush(Duration::from_secs(3)).await {
        eprintln!("Analyzer-G audit shutdown flush incomplete");
    }
    let _ = tokio::task::spawn_blocking(move || telemetry.shutdown()).await;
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
