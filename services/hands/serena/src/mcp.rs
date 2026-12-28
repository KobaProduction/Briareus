//! MCP transport adapter; the upstream tool catalog and payload remain opaque.
mod handler;
mod responses;
#[cfg(test)]
mod tests;

use crate::{
    config::{self, Project, Rejected, Settings},
    projects::{INTERNAL_CATEGORY_KEY, INTERNAL_OUTCOME_KEY, INTERNAL_STAGE_KEY, Manager},
};
use anyhow::{Context, Result, ensure};
use briareus_guidance::{Authority, help as unified_help, storage::GuidanceRepository};
use briareus_hand_core::{
    DiscoveryConfig, DiscoveryRegistry, HandError, ServiceIdentity, Telemetry, TelemetryConfig,
    ToolOutcome,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use handler::{Hand, scoped_catalog};
use responses::{
    failure_detail, invalid, local_reply, public_error, remove_string_argument,
    require_empty_arguments, strip_private_metadata, tool_error, tool_outcome,
};
use rmcp::{
    ErrorData, ServerHandler,
    model::*,
    service::{RequestContext, RoleServer},
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    net::SocketAddr,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio::sync::watch;

fn telemetry_config(environment: &str) -> Result<TelemetryConfig> {
    Ok(TelemetryConfig {
        endpoint: config::read("OTEL_ENDPOINT", ""),
        bearer_token: config::read("OTEL_BEARER_TOKEN", ""),
        environment: environment.to_owned(),
        service_name: config::read("OTEL_SERVICE_NAME", "briareus-serena"),
        scope: "serena".into(),
        namespace: config::read("OTEL_NAMESPACE", "briareus"),
        metric_interval: Duration::from_millis(config::number(
            "OTEL_METRIC_EXPORT_INTERVAL_MS",
            30000,
            1,
            u64::MAX,
        )?),
    })
}

async fn start_telemetry(environment: &str) -> Result<Telemetry> {
    let settings = telemetry_config(environment)?;
    Ok(tokio::task::spawn_blocking(move || Telemetry::start(settings)).await??)
}

fn discovery_registry(
    environment: &str,
    identity: &ServiceIdentity,
) -> Result<Option<DiscoveryRegistry>> {
    Ok(DiscoveryRegistry::new(
        DiscoveryConfig {
            enabled: config::flag("RUST_MCP_DISCOVERY_ENABLED", false)?,
            valkey_url: config::read("VALKEY_URL", "redis://valkey:6379/0"),
            username: config::read("VALKEY_USERNAME", "default"),
            password: config::read("VALKEY_PASSWORD", ""),
            namespace: config::read("VALKEY_NAMESPACE", "briareus:v1"),
            environment: environment.to_owned(),
        },
        identity,
        &uuid::Uuid::new_v4().simple().to_string(),
    )?)
}

fn private_mcp_settings() -> PrivateMcpSettings {
    PrivateMcpSettings::from_csv(
        std::env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        std::env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    )
}

fn listen_address() -> Result<SocketAddr> {
    Ok(format!(
        "{}:{}",
        config::read("BIND_HOST", "127.0.0.1"),
        config::number("PORT", 8000, 1, 65535)?
    )
    .parse()?)
}

fn build_router(
    manager: Arc<Manager>,
    telemetry: Telemetry,
    identity: ServiceIdentity,
    environment: String,
    user_guidance: Option<(GuidanceRepository, Authority)>,
) -> axum::Router {
    private_mcp_router(
        Hand {
            manager,
            telemetry,
            user_guidance,
        },
        identity,
        environment,
        private_mcp_settings(),
    )
}

struct DiscoveryRuntime {
    stop: watch::Sender<bool>,
    registration: Option<tokio::task::JoinHandle<()>>,
}

async fn announce_discovery(discovery: Option<DiscoveryRegistry>) -> Result<DiscoveryRuntime> {
    let (stop, receiver) = watch::channel(false);
    let registration = if let Some(discovery) = discovery {
        discovery.announce().await?;
        Some(Arc::new(discovery).launch(receiver))
    } else {
        None
    };
    Ok(DiscoveryRuntime { stop, registration })
}

async fn stop_discovery(runtime: DiscoveryRuntime) {
    let _ = runtime.stop.send(true);
    if let Some(registration) = runtime.registration {
        let _ = registration.await;
    }
}

fn start_project_reaper(manager: Arc<Manager>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(manager.settings.sweep).await;
            manager.reap().await;
        }
    })
}

async fn stop_project_reaper(reaper: tokio::task::JoinHandle<()>) {
    reaper.abort();
    let _ = reaper.await;
}

async fn stop_telemetry(telemetry: Telemetry) {
    let _ = tokio::task::spawn_blocking(move || telemetry.shutdown()).await;
}

async fn serve_until_shutdown(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    manager: Arc<Manager>,
) -> Result<()> {
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            manager.begin_shutdown();
        })
        .await?;
    Ok(())
}

fn serena_catalog_provider(manager: Arc<Manager>) -> briareus_guidance::admin::CatalogProvider {
    let manager = manager.clone();
    Arc::new(move || {
        let manager = manager.clone();
        Box::pin(async move {
            let tools = manager
                .catalog()
                .await
                .and_then(scoped_catalog)
                .map_err(|_| axum::http::StatusCode::SERVICE_UNAVAILABLE)?;
            Ok(tools.iter().map(briareus_guidance::help::choice).collect())
        })
    })
}

async fn serena_guidance(
    manager: &Arc<Manager>,
    token: &str,
) -> Result<Option<briareus_guidance::admin::GuidanceAdmin>> {
    let mut guidance = briareus_guidance::admin::GuidanceAdmin::from_environment(
        "serena",
        token,
        "Call get_help for Serena guidance.",
        include_str!("SKILL.md"),
        Vec::new(),
    )
    .await?;
    if let Some(admin) = &mut guidance {
        admin.catalog = Some(serena_catalog_provider(manager.clone()));
    }
    Ok(guidance)
}

struct Guidance {
    user: Option<(GuidanceRepository, Authority)>,
    admin: Option<briareus_guidance::admin::GuidanceAdmin>,
}

fn compose_serena_app(
    manager: Arc<Manager>,
    telemetry: Telemetry,
    identity: ServiceIdentity,
    environment: String,
    guidance: Guidance,
) -> axum::Router {
    let app = build_router(
        manager.clone(),
        telemetry.clone(),
        identity,
        environment,
        guidance.user,
    );
    if let Some(admin) = guidance.admin {
        app.merge(admin.router("/internal/serena/v1/guidance"))
    } else {
        app
    }
}

async fn serena_app(
    manager: Arc<Manager>,
    telemetry: Telemetry,
    identity: ServiceIdentity,
    environment: String,
) -> Result<axum::Router> {
    let token = config::read("BRIAREUS_SERVICE_TOKEN", "");
    let guidance = serena_guidance(&manager, &token).await?;
    let user_guidance = guidance.as_ref().and_then(|admin| {
        Authority::new(&token, &environment, "serena")
            .map(|authority| (admin.repository.clone(), authority))
    });
    Ok(compose_serena_app(
        manager,
        telemetry,
        identity,
        environment,
        Guidance {
            user: user_guidance,
            admin: guidance,
        },
    ))
}

enum ProjectCleanup {
    Reaper(tokio::task::JoinHandle<()>),
    Scheduler(briareus_scheduler::Worker, tokio::task::JoinHandle<()>),
}
impl ProjectCleanup {
    fn start(
        manager: Arc<Manager>,
        queue: Option<briareus_scheduler::Queue>,
        telemetry: Telemetry,
    ) -> Self {
        match queue {
            None => Self::Reaper(start_project_reaper(manager)),
            Some(q) => start_scheduler(manager, q, telemetry),
        }
    }
    async fn stop(self) {
        match self {
            Self::Reaper(task) => stop_project_reaper(task).await,
            Self::Scheduler(worker, feed) => {
                feed.abort();
                worker.shutdown(Duration::from_secs(8)).await;
            }
        }
    }
}

fn start_scheduler(
    manager: Arc<Manager>,
    queue: briareus_scheduler::Queue,
    telemetry: Telemetry,
) -> ProjectCleanup {
    let report: briareus_scheduler::Reporter = Arc::new(move |component, category| {
        telemetry.record_background_failure(component, category)
    });
    let owner = manager.clone();
    let worker = briareus_scheduler::Worker::start(
        queue.clone(),
        1,
        move |job| {
            let owner = owner.clone();
            async move { owner.expire(&job).await }
        },
        report.clone(),
    );
    let feed = tokio::spawn(project_activity(manager, queue, report));
    ProjectCleanup::Scheduler(worker, feed)
}

async fn project_activity(
    manager: Arc<Manager>,
    queue: briareus_scheduler::Queue,
    report: briareus_scheduler::Reporter,
) {
    manager
        .activity
        .run(
            queue,
            "stop_project",
            || manager.settings.idle.as_secs(),
            report,
        )
        .await;
}

fn with_scheduler(app: axum::Router, queue: Option<&briareus_scheduler::Queue>) -> axum::Router {
    match queue {
        Some(q) => app.merge(briareus_scheduler::router(
            q.clone(),
            &config::read("BRIAREUS_SERVICE_TOKEN", ""),
        )),
        None => app,
    }
}
fn project_manager() -> Result<Arc<Manager>> {
    Ok(Arc::new(Manager::new(Settings::from_env()?)?))
}
pub async fn run() -> Result<()> {
    let manager = project_manager()?;
    let environment = config::read("DEPLOYMENT_ENVIRONMENT", "");
    let telemetry = start_telemetry(&environment).await?;
    let identity = ServiceIdentity::new("serena", "Serena", "server")?;
    let discovery = discovery_registry(&environment, &identity)?;
    let app = serena_app(manager.clone(), telemetry.clone(), identity, environment).await?;
    let queue = briareus_scheduler::Queue::open("serena", briareus_scheduler::idle_guard).await?;
    let app = with_scheduler(app, queue.as_ref());
    let listener = tokio::net::TcpListener::bind(listen_address()?).await?;
    let discovery = announce_discovery(discovery).await?;
    let cleanup = ProjectCleanup::start(manager.clone(), queue, telemetry.clone());
    let served = serve_until_shutdown(listener, app, manager.clone()).await;
    cleanup.stop().await;
    manager.close().await;
    stop_discovery(discovery).await;
    stop_telemetry(telemetry).await;
    served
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
