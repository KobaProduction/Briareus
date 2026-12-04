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
    if !config.listen.ip().is_loopback() {
        ensure!(
            config.exclusive_workers,
            "Explicit exclusive ownership of Java workers is required"
        );
        ensure!(
            !config.engine_token.is_empty() && !config.service_token.is_empty(),
            "Native private deployment requires engine and service tokens"
        );
    }
    // This migration branch is a private candidate, not an advertised replacement.
    ensure!(
        !matches!(
            std::env::var("RUST_MCP_DISCOVERY_ENABLED").as_deref(),
            Ok("1" | "true")
        ),
        "Service discovery is disabled until cutover acceptance"
    );
    let engines = config
        .worker_urls
        .iter()
        .map(|url| Engine::new(url, &config.engine_token, &config.trusted_hosts))
        .collect::<Result<Vec<_>, _>>()?;
    let transfers = match std::env::var("SERVER_MOUNT_PATH") {
        Ok(root) => Some(briareus_analyzer_g::transfer::Transfers::new(
            std::path::Path::new(&root),
            std::env::var("FILE_UPLOAD_MAX_BYTES")
                .unwrap_or_else(|_| "8589934592".into())
                .parse()?,
        )?),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => return Err(error.into()),
    };
    let storage = match std::env::var("GHIDRA_PROJECTS_ROOT") {
        Ok(root) => Some(briareus_analyzer_g::project_storage::ProjectStorage::new(
            std::path::Path::new(&root),
        )?),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => return Err(error.into()),
    };
    let supervisor = match std::env::var("GHIDRA_WORKER_CONTROL_DIR") {
        Ok(root) => Some(briareus_analyzer_g::supervisor::Supervisor::new(
            std::path::Path::new(&root),
        )?),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => return Err(error.into()),
    };
    let session_settings = match std::env::var("GHIDRA_WORKER_CONTROL_DIR") {
        Ok(root) => Some(
            briareus_analyzer_g::session_settings::SessionSettings::open(
                std::path::Path::new(&root),
                std::env::var("GHIDRA_MCP_PROJECT_IDLE_TIMEOUT_SECONDS")
                    .unwrap_or_else(|_| "900".into())
                    .parse()?,
            )?,
        ),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => return Err(error.into()),
    };
    let jobs_root = std::env::var("ANALYZER_G_JOB_ROOT")
        .ok()
        .or_else(|| std::env::var("GHIDRA_WORKER_CONTROL_DIR").ok());
    let jobs = jobs_root
        .map(|root| {
            briareus_analyzer_g::jobs::Jobs::open(
                std::path::Path::new(&root),
                supervisor.clone(),
                config.allow_scripts,
            )
        })
        .transpose()?;
    ensure!(
        !config.allow_scripts || jobs.is_some(),
        "Managed script execution requires durable job storage"
    );
    if let Some(jobs) = &jobs {
        jobs.reconcile_restart()?;
    }
    let schema = engines[0].schema().await?;
    let catalog = Catalog::with_supervisor(
        schema.clone(),
        transfers.is_some(),
        storage.is_some(),
        true,
        supervisor.is_some(),
    )?
    .with_session_settings(session_settings.is_some())
    .with_jobs(&schema, jobs.is_some(), config.allow_scripts)?;
    // Match advertised descriptor contracts across all workers before routing.
    for engine in &engines[1..] {
        let other_schema = engine.schema().await?;
        let other = Catalog::with_supervisor(
            other_schema.clone(),
            transfers.is_some(),
            storage.is_some(),
            true,
            supervisor.is_some(),
        )?
        .with_session_settings(session_settings.is_some())
        .with_jobs(&other_schema, jobs.is_some(), config.allow_scripts)?;
        ensure!(catalog.same_contract(&other), "Worker catalogs differ");
    }
    let projects = ProjectPool::connect_with_storage(engines, storage).await?;
    let audit = AuditReporter::start(&config.panel_url, &config.service_token, config.audit)?;
    let telemetry =
        tokio::task::spawn_blocking(move || Telemetry::start(config.telemetry)).await??;
    let idle_task = session_settings.as_ref().map(|settings| {
        let settings = settings.clone();
        let projects = projects.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                if let Ok(timeout) = settings.timeout() {
                    projects.release_idle(timeout).await;
                }
            }
        })
    });
    let handler = Analyzer {
        catalog,
        projects,
        transfers,
        supervisor,
        session_settings,
        jobs,
        audit: audit.clone(),
        telemetry: telemetry.clone(),
    };
    let mut raw = handler.clone();
    raw.catalog = handler.catalog.raw_view()?;
    let raw_router = private_mcp_router(
        raw,
        config.identity.clone(),
        config.environment.clone(),
        config.private_http.clone(),
    );
    let app = private_mcp_router(
        handler,
        config.identity,
        config.environment,
        config.private_http,
    )
    .nest("/native", raw_router)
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
    if let Some(task) = idle_task {
        task.abort();
        let _ = task.await;
    }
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
