//! Skills Manager composition root; Gateway remains the public authorization owner.
mod config;
mod mcp;
mod webhook;

use std::{net::SocketAddr, sync::Arc};

use axum::{Router, routing::get};
use briareus_hand_core::{DiscoveryRegistry, ServiceIdentity, Telemetry};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use tokio::sync::watch;
use uuid::Uuid;

use crate::{config::Config, mcp::SkillsManager};
use briareus_skills_registry::{
    SkillStore,
    database::{Database, DatabaseSettings},
};

fn hand_router(
    handler: SkillsManager,
    store: SkillStore,
    identity: ServiceIdentity,
    environment: String,
    private_http: PrivateMcpSettings,
    service_token: &str,
    otel_enabled: bool,
) -> anyhow::Result<Router> {
    Ok(private_mcp_router(handler, identity, environment, private_http)
        .merge(briareus_skills_registry::routes::router(store, service_token)?)
        .route("/health/observability", get(move || async move {
            axum::Json(serde_json::json!({"otel_enabled": otel_enabled, "audit_owner": "gateway", "enabled": false, "queued_events": 0, "accepted_events": 0, "accepted_batches": 0, "failed_batches": 0, "dropped_events": 0}))
        })))
}

async fn serve_endpoints(
    address: SocketAddr,
    app: Router,
    webhook_app: Router,
) -> anyhow::Result<()> {
    let private = tokio::net::TcpListener::bind(address).await?;
    // Webhook-only ingress is independently routed by Coolify, not by Gateway.
    let webhook = tokio::net::TcpListener::bind(SocketAddr::new(address.ip(), 8001)).await?;
    tokio::try_join!(
        axum::serve(private, app).with_graceful_shutdown(shutdown_signal()),
        axum::serve(webhook, webhook_app).with_graceful_shutdown(shutdown_signal()),
    )?;
    Ok(())
}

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
    db.prepare_webhooks().await?;
    let store = SkillStore::new(db.clone());
    let telemetry =
        tokio::task::spawn_blocking(move || Telemetry::start(config.telemetry)).await??;
    let identity_key = briareus_skills_contracts::SkillsIdentityKey::new(
        &config.service_token,
        &config.discovery.environment,
    );
    let handler = SkillsManager::new(store.clone(), telemetry.clone()).with_identity(identity_key);
    let webhook_app = webhook::router(store.clone(), &config.service_token)?;
    let app = hand_router(
        handler,
        store,
        config.identity.clone(),
        config.discovery.environment.clone(),
        config.private_http,
        &config.service_token,
        telemetry.enabled(),
    )?;
    let discovery = DiscoveryRegistry::new(
        config.discovery,
        &config.identity,
        &Uuid::new_v4().simple().to_string(),
    )?;
    let (stop, receiver) = watch::channel(false);
    let registration = if let Some(discovery) = discovery {
        discovery.announce().await?;
        Some(Arc::new(discovery).launch(receiver))
    } else {
        None
    };
    let result = serve_endpoints(config.listen, app, webhook_app).await;
    let _ = stop.send(true);
    if let Some(registration) = registration {
        let _ = registration.await;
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
