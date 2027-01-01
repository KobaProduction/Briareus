//! Native Ghidra composition root; Gateway remains the public authorization owner.
mod config;
mod owners;
mod shutdown;
use owners::{OwnerServices, recover_if_requested, validate_runtime};

use std::{sync::Arc, time::Duration};

use anyhow::ensure;
use axum::routing::get;
use briareus_ghidra::{
    catalog::{CatalogRuntime, LiveCatalog},
    engine::Engine,
    jobs::Jobs,
    mcp::Ghidra,
    project_storage::ProjectStorage,
    projects::ProjectPool,
    session_settings::SessionSettings,
    supervisor::Supervisor,
    transfer::Transfers,
};
use briareus_hand_core::{DiscoveryConfig, DiscoveryRegistry, ServiceIdentity, Telemetry};
use briareus_mcp_runtime::private_mcp_router;
use tokio::sync::watch;
use uuid::Uuid;

fn guidance_catalog(handler: &Ghidra) -> briareus_guidance::admin::CatalogProvider {
    let catalog = handler.catalog.clone();
    let projects = handler.projects.clone();
    std::sync::Arc::new(move || {
        let catalog = catalog.clone();
        let projects = projects.clone();
        Box::pin(async move {
            let tools = catalog
                .refresh(&projects)
                .await
                .map_err(|_| axum::http::StatusCode::SERVICE_UNAVAILABLE)?
                .tools();
            Ok(tools.iter().map(briareus_guidance::help::choice).collect())
        })
    })
}

async fn configure_guidance(
    handler: &mut Ghidra,
    environment: &str,
) -> anyhow::Result<Option<briareus_guidance::admin::GuidanceAdmin>> {
    let token = std::env::var("BRIAREUS_SERVICE_TOKEN").unwrap_or_default();
    let mut guidance = briareus_guidance::admin::GuidanceAdmin::from_environment(
        "ghidra",
        &token,
        "Call get_help for Ghidra guidance.",
        include_str!("SKILL.md"),
        Vec::new(),
    )
    .await?;
    if let Some(admin) = &mut guidance {
        admin.catalog = Some(guidance_catalog(handler));
        let authority = briareus_guidance::Authority::new(&token, environment, "ghidra")
            .ok_or_else(|| anyhow::anyhow!("Ghidra guidance authority unavailable"))?;
        handler.user_guidance = Some((admin.repository.clone(), authority));
    }
    Ok(guidance)
}

async fn start_telemetry(config: &config::Config) -> anyhow::Result<Telemetry> {
    let telemetry_config = config.telemetry.clone();
    Ok(tokio::task::spawn_blocking(move || Telemetry::start(telemetry_config)).await??)
}

async fn probe_available_schemas(
    engines: &[Engine],
) -> anyhow::Result<Vec<briareus_ghidra::engine::NativeSchema>> {
    let mut schemas = Vec::new();
    for (index, engine) in engines.iter().enumerate() {
        if engine.has_pending_operation()? {
            continue;
        }
        match engine.probe_schema().await {
            Ok(schema) => schemas.push(schema),
            Err(error) => eprintln!("Ghidra worker {index} schema unavailable: {error}"),
        }
    }
    Ok(schemas)
}

async fn agreed_catalog(
    engines: &[Engine],
    runtime: CatalogRuntime,
) -> anyhow::Result<LiveCatalog> {
    let mut schemas = probe_available_schemas(engines).await?;
    let mut schemas = schemas.drain(..);
    let first = schemas.next();
    let catalog = if let Some(schema) = first {
        runtime.build(schema)?
    } else {
        eprintln!(
            "Ghidra starts in recovery-only mode; refresh the native catalog after restoring workers"
        );
        runtime.recovery_only()
    };
    for schema in schemas {
        let other = runtime.build(schema)?;
        ensure!(catalog.same_contract(&other), "Worker catalogs differ");
    }
    Ok(LiveCatalog::new(catalog, runtime))
}

async fn idle_release_loop(
    settings: SessionSettings,
    projects: ProjectPool,
    mut stopped: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            _ = stopped.changed() => break,
            _ = tokio::time::sleep(Duration::from_secs(5)) => {
                if *stopped.borrow() {
                    break;
                }
                if let Ok(timeout) = settings.timeout() {
                    projects.release_idle(timeout).await;
                }
            }
        }
    }
}

fn start_idle_release(
    projects: &ProjectPool,
    settings: Option<&SessionSettings>,
) -> (watch::Sender<bool>, Option<tokio::task::JoinHandle<()>>) {
    let (stop, receiver) = watch::channel(false);
    let task = settings.map(|settings| {
        tokio::spawn(idle_release_loop(
            settings.clone(),
            projects.clone(),
            receiver,
        ))
    });
    (stop, task)
}

// A lifecycle owns all cleanup of idle releases, native sessions and telemetry.
// A still-running managed job retains its lease and is never closed underneath.
struct IdleLifecycle {
    scheduler: Option<scheduling::Schedule>,
    projects: ProjectPool,
    jobs: Option<Jobs>,
    telemetry: Telemetry,
    idle_stop: watch::Sender<bool>,
    idle_task: Option<tokio::task::JoinHandle<()>>,
}

use briareus_ghidra::scheduling;
impl IdleLifecycle {
    fn owner_routes(&self, handler: &Ghidra, reads: axum::Router) -> axum::Router {
        self.projects
            .policy_router()
            .merge(reads)
            .merge(self.projects.restart_router(
                handler.supervisor.clone(),
                self.jobs.clone(),
                handler.catalog.clone(),
            ))
    }

    fn with_scheduler(&self, app: axum::Router, token: &str, owner: axum::Router) -> axum::Router {
        match &self.scheduler {
            Some(s) => app.merge(briareus_scheduler::router_with_owner_routes(
                s.queue.clone(),
                token,
                owner,
            )),
            None => app.merge(briareus_scheduler::protected_routes(token, owner)),
        }
    }
    fn scheduler_reporter(telemetry: Telemetry) -> briareus_scheduler::Reporter {
        Arc::new(move |component, category| {
            telemetry.record_background_failure(component, category)
        })
    }
    async fn new(
        projects: ProjectPool,
        telemetry: Telemetry,
        settings: Option<&SessionSettings>,
        jobs: Option<Jobs>,
    ) -> anyhow::Result<Self> {
        let report = Self::scheduler_reporter(telemetry.clone());
        let scheduler = scheduling::start(&projects, settings, report, jobs.clone()).await?;
        let (idle_stop, idle_task) =
            start_idle_release(&projects, settings.filter(|_| scheduler.is_none()));
        Ok(Self {
            projects,
            jobs,
            telemetry,
            idle_stop,
            idle_task,
            scheduler,
        })
    }

    async fn stop_idle_task(
        idle_task: Option<tokio::task::JoinHandle<()>>,
        deadline: tokio::time::Instant,
    ) {
        if let Some(mut task) = idle_task
            && tokio::time::timeout_at(deadline, &mut task).await.is_err()
        {
            task.abort(); // Unknown native outcomes retain their durable fences.
            let _ = task.await;
        }
    }
    async fn shutdown(self, deadline: tokio::time::Instant) {
        let drain_until = deadline - Duration::from_secs(65);
        let _ = self.idle_stop.send(true);
        tokio::join!(
            stop_schedule(self.scheduler, drain_until),
            Self::stop_idle_task(self.idle_task, drain_until),
            drain_jobs_for_shutdown(self.jobs, deadline)
        );
        let shutdown = self.projects.shutdown_sessions_until(deadline).await;
        if shutdown["complete"] != true {
            eprintln!("Ghidra shutdown did not close every session: {}", shutdown);
        }
        let settle = scheduling::settle(&self.projects);
        if !matches!(tokio::time::timeout_at(deadline, settle).await, Ok(Ok(()))) {
            eprintln!("Ghidra scheduler cleanup incomplete");
        }
        let _ = tokio::task::spawn_blocking(move || self.telemetry.shutdown()).await;
    }
}

async fn stop_schedule(schedule: Option<scheduling::Schedule>, deadline: tokio::time::Instant) {
    if let Some(schedule) = schedule {
        schedule.shutdown_until(deadline).await;
    }
}

async fn drain_jobs_for_shutdown(jobs: Option<Jobs>, deadline: tokio::time::Instant) {
    if let Some(jobs) = jobs {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let budget = remaining
            .saturating_sub(Duration::from_secs(65))
            .min(Duration::from_secs(90));
        if let Err(error) = jobs.drain_for_shutdown(budget).await {
            eprintln!("Ghidra managed jobs did not finish during shutdown: {error}");
        }
    }
}

struct DiscoveryTask {
    stop: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl DiscoveryTask {
    async fn start(discovery: Option<DiscoveryRegistry>) -> anyhow::Result<Self> {
        let (stop, receiver) = watch::channel(false);
        let task = if let Some(discovery) = discovery {
            discovery.announce().await?;
            Some(Arc::new(discovery).launch(receiver))
        } else {
            None
        };
        Ok(Self { stop, task })
    }

    async fn shutdown(self, deadline: tokio::time::Instant) {
        let _ = self.stop.send(true);
        if let Some(mut task) = self.task
            && tokio::time::timeout_at(deadline, &mut task).await.is_err()
        {
            task.abort();
        }
    }
}

// Registration is deliberately after successful listener bind and agreed
// worker catalog. Shutdown drains HTTP before releasing project ownership.
struct ReadyService {
    identity: ServiceIdentity,
    discovery: DiscoveryConfig,
    listen: std::net::SocketAddr,
    app: axum::Router,
    lifecycle: IdleLifecycle,
}

impl ReadyService {
    fn new(
        config: config::Config,
        handler: Ghidra,
        lifecycle: IdleLifecycle,
        reads: axum::Router,
    ) -> Self {
        let owner = lifecycle.owner_routes(&handler, reads);
        let app = private_mcp_router(
            handler,
            config.identity.clone(),
            config.discovery.environment.clone(),
            config.private_http,
        );
        let app = lifecycle.with_scheduler(app, &config.service_token, owner);
        let enabled = lifecycle.telemetry.enabled();
        Self {
            identity: config.identity,
            discovery: config.discovery,
            listen: config.listen,
            app: observability_route(app, enabled),
            lifecycle,
        }
    }

    async fn serve(self) -> anyhow::Result<()> {
        self.lifecycle
            .projects
            .start_statistics_events(&self.discovery)?;
        let discovery = DiscoveryRegistry::new(
            self.discovery,
            &self.identity,
            &Uuid::new_v4().simple().to_string(),
        )?;
        let listener = tokio::net::TcpListener::bind(self.listen).await?;
        let registration = DiscoveryTask::start(discovery).await?;
        let stop = shutdown::serve(listener, self.app, self.lifecycle.jobs.clone());
        let (result, deadline) = stop.await;
        tokio::join!(
            registration.shutdown(deadline),
            self.lifecycle.shutdown(deadline)
        );
        result?;
        Ok(())
    }
}

fn observability_route(app: axum::Router, enabled: bool) -> axum::Router {
    app.route(
        "/health/observability",
        get(move || async move {
            axum::Json(serde_json::json!({
                "otel_enabled": enabled, "audit_owner": "gateway",
                "enabled": false, "queued_events": 0, "accepted_events": 0,
                "accepted_batches": 0, "failed_batches": 0, "dropped_events": 0
            }))
        }),
    )
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = config::Config::from_env()?;
    validate_runtime(&config)?;
    let owners = OwnerServices::open(&config)?;
    if recover_if_requested(&config, &owners.engines, &owners.jobs).await? {
        return Ok(());
    }
    owners.start(config).await?.serve().await
}

fn stop_admission(jobs: Option<Jobs>) {
    if let Some(jobs) = jobs
        && let Err(error) = jobs.begin_shutdown()
    {
        eprintln!("Ghidra could not stop job admission: {error}");
    }
}

async fn wait_for_signal() {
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
