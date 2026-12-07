//! Skills Manager composition root; Gateway remains the public authorization owner.
mod config;
mod mcp;

use std::{sync::Arc, time::Duration};

use axum::routing::get;
use briareus_hand_core::{AuditReporter, DiscoveryRegistry, Telemetry};
use briareus_mcp_runtime::private_mcp_router;
use tokio::sync::watch;
use uuid::Uuid;

use crate::{config::Config, mcp::SkillsManager};
use briareus_skills_registry::{
    SkillStore,
    database::{Database, DatabaseSettings},
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let db = Database::connect(DatabaseSettings::from_env("SKILLS_")?).await?;
    match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [arg] if arg == "--init-empty" => {
            db.initialize_empty().await?;
            db.close().await;
            println!("Initialized empty Skills Manager registry");
            return Ok(());
        }
        [arg] if arg == "--migrate-legacy" => {
            let Database::Sqlite(_) = &db else {
                anyhow::bail!("PostgreSQL transfers during normal owner startup");
            };
            let path = std::env::var("SKILLS_LEGACY_SQLITE_PATH")?;
            anyhow::ensure!(!path.is_empty(), "legacy SQLite path required");
            let legacy = Database::connect(DatabaseSettings::Sqlite(path.into())).await?;
            let counts = SkillStore::copy_legacy(&legacy, &db).await?;
            legacy.close().await;
            db.close().await;
            println!(
                "Transferred {} sources and {} revisions",
                counts.0, counts.1
            );
            return Ok(());
        }
        [] => {}
        _ => anyhow::bail!("unknown Skills Manager command"),
    }
    let config = Config::from_env()?;
    if matches!(&db, Database::Postgres(_)) {
        SkillStore::prepare_postgres(&db).await?;
    }
    db.require_ready().await?;
    db.prepare_delegation().await?;
    let store = SkillStore::new(db.clone());
    let audit = AuditReporter::start(&config.panel_url, &config.service_token, config.audit)?;
    let telemetry =
        tokio::task::spawn_blocking(move || Telemetry::start(config.telemetry)).await??;
    let identity_key = briareus_skills_contracts::SkillsIdentityKey::new(
        &config.service_token,
        &config.discovery.environment,
    );
    let handler = SkillsManager::new(store.clone(), audit.clone(), telemetry.clone())
        .with_identity(identity_key);
    let audit_status = audit.clone();
    let otel_enabled = telemetry.enabled();
    let app = private_mcp_router(
        handler,
        config.identity.clone(),
        config.discovery.environment.clone(),
        config.private_http,
    )
    .merge(briareus_skills_registry::routes::router(
        store,
        &config.service_token,
    )?)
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
    if !audit.flush(Duration::from_secs(3)).await {
        eprintln!("Skills Manager audit shutdown flush incomplete");
    }
    let _ = tokio::task::spawn_blocking(move || telemetry.shutdown()).await;
    db.close().await;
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
