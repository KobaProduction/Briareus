//! Skills Manager composition root; Gateway remains the public authorization owner.
mod config;
mod mcp;
mod polling;
mod sync_telemetry;
mod webhook;

use std::{net::SocketAddr, sync::Arc};

use axum::{Router, routing::get};
use briareus_hand_core::{DiscoveryRegistry, ServiceIdentity, Telemetry};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use tokio::{sync::watch, task::JoinHandle};
use uuid::Uuid;

use crate::{config::Config, mcp::SkillsManager, sync_telemetry::SyncTelemetry};
use briareus_skills_registry::{
    SkillStore,
    database::{Database, DatabaseSettings},
};

struct HandRouterOptions {
    identity: ServiceIdentity,
    environment: String,
    private_http: PrivateMcpSettings,
    service_token: String,
    otel_enabled: bool,
}

struct Runtime {
    address: SocketAddr,
    app: Router,
    webhook_app: Router,
    polling_task: JoinHandle<()>,
    stop: watch::Sender<bool>,
    registration: Option<JoinHandle<()>>,
    telemetry: Telemetry,
    db: Database,
}

fn observability_health(otel_enabled: bool) -> serde_json::Value {
    serde_json::json!({
        "otel_enabled": otel_enabled, "audit_owner": "gateway", "enabled": false,
        "queued_events": 0, "accepted_events": 0, "accepted_batches": 0,
        "failed_batches": 0, "dropped_events": 0,
    })
}

fn attach_admin_routes(
    router: Router,
    store: SkillStore,
    service_token: &str,
    health: serde_json::Value,
) -> anyhow::Result<Router> {
    let admin = briareus_skills_registry::routes::router(store, service_token)?;
    Ok(router.merge(admin).route(
        "/health/observability",
        get(move || async move { axum::Json(health) }),
    ))
}

fn hand_router(
    handler: SkillsManager,
    store: SkillStore,
    options: HandRouterOptions,
) -> anyhow::Result<Router> {
    let health = observability_health(options.otel_enabled);
    let private = private_mcp_router(
        handler,
        options.identity,
        options.environment,
        options.private_http,
    );
    attach_admin_routes(private, store, &options.service_token, health)
}

async fn serve_listeners(
    private: tokio::net::TcpListener,
    webhook: tokio::net::TcpListener,
    app: Router,
    webhook_app: Router,
) -> anyhow::Result<()> {
    tokio::try_join!(
        axum::serve(private, app).with_graceful_shutdown(shutdown_signal()),
        axum::serve(webhook, webhook_app).with_graceful_shutdown(shutdown_signal()),
    )?;
    Ok(())
}

async fn serve_endpoints(
    address: SocketAddr,
    app: Router,
    webhook_app: Router,
) -> anyhow::Result<()> {
    let private = tokio::net::TcpListener::bind(address).await?;
    // Webhook-only ingress is independently routed by Coolify, not by Gateway.
    let webhook = tokio::net::TcpListener::bind(SocketAddr::new(address.ip(), 8001)).await?;
    serve_listeners(private, webhook, app, webhook_app).await
}

async fn connect_registry() -> anyhow::Result<Database> {
    Database::connect(DatabaseSettings::from_env("SKILLS_")?).await
}

async fn initialize_empty_command(db: &Database) -> anyhow::Result<bool> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [arg] if arg == "--init-empty" => {
            db.initialize_empty().await?;
            db.close().await;
            println!("Initialized empty Skills Manager registry");
            Ok(true)
        }
        [] => Ok(false),
        _ => anyhow::bail!("unknown Skills Manager command"),
    }
}

async fn prepare_registry(db: &Database) -> anyhow::Result<()> {
    if matches!(db, Database::Postgres(_)) {
        SkillStore::prepare_postgres(db).await?;
    }
    db.require_ready().await?;
    db.prepare_webhooks().await?;
    Ok(())
}

async fn start_telemetry(config: briareus_hand_core::TelemetryConfig) -> anyhow::Result<Telemetry> {
    tokio::task::spawn_blocking(move || Telemetry::start(config))
        .await?
        .map_err(|error| anyhow::anyhow!(error.to_string()))
}

async fn launch_discovery(
    discovery: Option<DiscoveryRegistry>,
    receiver: watch::Receiver<bool>,
) -> anyhow::Result<Option<JoinHandle<()>>> {
    let Some(discovery) = discovery else {
        return Ok(None);
    };
    discovery.announce().await?;
    Ok(Some(Arc::new(discovery).launch(receiver)))
}

fn discovery_registry(config: &Config) -> anyhow::Result<Option<DiscoveryRegistry>> {
    Ok(DiscoveryRegistry::new(
        config.discovery.clone(),
        &config.identity,
        &Uuid::new_v4().simple().to_string(),
    )?)
}

async fn announce_discovery(
    config: &Config,
) -> anyhow::Result<(watch::Sender<bool>, Option<JoinHandle<()>>)> {
    let discovery = discovery_registry(config)?;
    let (stop, receiver) = watch::channel(false);
    let registration = launch_discovery(discovery, receiver).await?;
    Ok((stop, registration))
}

fn hand_router_options(config: &Config, telemetry: &Telemetry) -> HandRouterOptions {
    HandRouterOptions {
        identity: config.identity.clone(),
        environment: config.discovery.environment.clone(),
        private_http: config.private_http.clone(),
        service_token: config.service_token.clone(),
        otel_enabled: telemetry.enabled(),
    }
}

struct OwnerApps {
    app: Router,
    webhook_app: Router,
    polling_task: JoinHandle<()>,
}

async fn skills_guidance(
    config: &Config,
    mut handler: SkillsManager,
) -> anyhow::Result<(
    SkillsManager,
    Option<briareus_guidance::admin::GuidanceAdmin>,
)> {
    let guidance = briareus_guidance::admin::GuidanceAdmin::from_environment(
        "skills_manager",
        &config.service_token,
        "Call get_help for Skills Manager guidance.",
        include_str!("../README.md"),
        handler.guidance_tools(),
    )
    .await?;
    if let Some(admin) = &guidance {
        let authority = briareus_guidance::Authority::new(
            &config.service_token,
            &config.discovery.environment,
            "skills-manager",
        )
        .ok_or_else(|| anyhow::anyhow!("Skills Manager guidance authority unavailable"))?;
        handler = handler.with_guidance(admin.repository.clone(), authority);
    }
    Ok((handler, guidance))
}

async fn build_owner_apps(
    config: &Config,
    db: &Database,
    telemetry: &Telemetry,
) -> anyhow::Result<OwnerApps> {
    let sync_telemetry = SyncTelemetry::new(telemetry);
    let store = SkillStore::new(db.clone()).with_sync_observer(Arc::new(sync_telemetry.clone()));
    let handler = SkillsManager::new(store.clone(), telemetry.clone());
    let (handler, guidance) = skills_guidance(config, handler).await?;
    let webhook_app =
        webhook::router(store.clone(), &config.service_token, sync_telemetry.clone())?;
    let polling_task = tokio::spawn(polling::worker(store.clone(), sync_telemetry));
    let options = hand_router_options(config, telemetry);
    let app = hand_router(handler, store, options)?;
    let app = match guidance {
        Some(admin) => app.merge(admin.router("/internal/skills-manager/v1/guidance")),
        None => app,
    };
    Ok(OwnerApps {
        app,
        webhook_app,
        polling_task,
    })
}

async fn build_runtime(
    config: Config,
    db: Database,
    telemetry: Telemetry,
) -> anyhow::Result<Runtime> {
    let apps = build_owner_apps(&config, &db, &telemetry).await?;
    let (stop, registration) = announce_discovery(&config).await?;
    Ok(Runtime {
        address: config.listen,
        app: apps.app,
        webhook_app: apps.webhook_app,
        polling_task: apps.polling_task,
        stop,
        registration,
        telemetry,
        db,
    })
}

async fn serve_runtime(runtime: Runtime) -> anyhow::Result<()> {
    let result = serve_endpoints(runtime.address, runtime.app, runtime.webhook_app).await;
    runtime.polling_task.abort();
    let _ = runtime.polling_task.await;
    let _ = runtime.stop.send(true);
    if let Some(registration) = runtime.registration {
        let _ = registration.await;
    }
    let _ = tokio::task::spawn_blocking(move || runtime.telemetry.shutdown()).await;
    runtime.db.close().await;
    result?;
    Ok(())
}

async fn run_service(config: Config, db: Database) -> anyhow::Result<()> {
    prepare_registry(&db).await?;
    let telemetry = start_telemetry(config.telemetry.clone()).await?;
    serve_runtime(build_runtime(config, db, telemetry).await?).await
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let db = connect_registry().await?;
    if initialize_empty_command(&db).await? {
        return Ok(());
    }
    run_service(Config::from_env()?, db).await
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = terminate => {} }
}
