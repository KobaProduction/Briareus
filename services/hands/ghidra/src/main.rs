//! Native Ghidra composition root; Gateway remains the public authorization owner.
mod config;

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

fn validate_private_runtime(config: &config::Config) -> anyhow::Result<()> {
    ensure!(
        config.exclusive_workers,
        "Explicit exclusive ownership of Java workers is required"
    );
    ensure!(
        !config.engine_token.is_empty() && !config.service_token.is_empty(),
        "Native private deployment requires engine and service tokens"
    );
    Ok(())
}

fn validate_runtime(config: &config::Config) -> anyhow::Result<()> {
    ensure!(
        !config.worker_urls.is_empty(),
        "GHIDRA_MCP_WORKER_URLS is required"
    );
    ensure!(
        config.worker_urls.len() <= 64,
        "At most 64 configured workers are supported"
    );
    if !config.listen.ip().is_loopback() {
        validate_private_runtime(config)?;
    }
    Ok(())
}

fn configured_engines(config: &config::Config) -> anyhow::Result<Vec<Engine>> {
    let engines = config
        .worker_urls
        .iter()
        .map(|url| Engine::new(url, &config.engine_token, &config.trusted_hosts))
        .collect::<Result<Vec<_>, _>>()?;
    for (index, engine) in engines.iter().enumerate() {
        ensure!(
            !engines[..index]
                .iter()
                .any(|other| other.same_origin(engine)),
            "Duplicate native worker origins"
        );
    }
    Ok(engines)
}

fn configured_transfers() -> anyhow::Result<Option<Transfers>> {
    match std::env::var("SERVER_MOUNT_PATH") {
        Ok(root) => Ok(Some(Transfers::new(
            std::path::Path::new(&root),
            std::env::var("FILE_UPLOAD_MAX_BYTES")
                .unwrap_or_else(|_| "8589934592".into())
                .parse()?,
        )?)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn configured_storage() -> anyhow::Result<Option<ProjectStorage>> {
    match std::env::var("GHIDRA_PROJECTS_ROOT") {
        Ok(root) => Ok(Some(ProjectStorage::new(std::path::Path::new(&root))?)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn configured_supervisor() -> anyhow::Result<Option<Supervisor>> {
    match std::env::var("GHIDRA_WORKER_CONTROL_DIR") {
        Ok(root) => Ok(Some(Supervisor::new(std::path::Path::new(&root))?)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn configured_session_settings() -> anyhow::Result<Option<SessionSettings>> {
    match std::env::var("GHIDRA_WORKER_CONTROL_DIR") {
        Ok(root) => Ok(Some(SessionSettings::open(
            std::path::Path::new(&root),
            std::env::var("GHIDRA_MCP_PROJECT_IDLE_TIMEOUT_SECONDS")
                .unwrap_or_else(|_| "900".into())
                .parse()?,
        )?)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn configured_jobs(
    supervisor: Option<Supervisor>,
    allow_scripts: bool,
) -> anyhow::Result<Option<Jobs>> {
    let jobs_root = std::env::var("GHIDRA_MCP_JOB_ROOT")
        .ok()
        .or_else(|| std::env::var("GHIDRA_WORKER_CONTROL_DIR").ok());
    jobs_root
        .map(|root| {
            Jobs::open(
                std::path::Path::new(&root),
                supervisor.clone(),
                allow_scripts,
            )
        })
        .transpose()
        .map_err(Into::into)
}

fn fenced_engines(
    engines: Vec<Engine>,
    supervisor: Option<&Supervisor>,
) -> anyhow::Result<Vec<Engine>> {
    match supervisor {
        None => Ok(engines),
        Some(supervisor) => engines
            .into_iter()
            .enumerate()
            .map(|(index, engine)| engine.with_worker_fence(supervisor.clone(), index))
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into),
    }
}

fn recovery_index(config: &config::Config) -> anyhow::Result<Option<usize>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return Ok(None);
    }
    ensure!(
        args.len() == 3 && args[0] == "--recover-worker" && args[2] == "--discard-unsaved",
        "Usage: briareus-ghidra --recover-worker INDEX --discard-unsaved"
    );
    ensure!(
        config.exclusive_workers,
        "Offline recovery requires explicit exclusive worker ownership"
    );
    Ok(Some(args[1].parse()?))
}

async fn recover_if_requested(
    config: &config::Config,
    engines: &[Engine],
    jobs: Option<&Jobs>,
) -> anyhow::Result<bool> {
    let Some(index) = recovery_index(config)? else {
        return Ok(false);
    };
    let engine = engines
        .get(index)
        .ok_or_else(|| anyhow::anyhow!("unknown worker index"))?;
    let result = engine.recover_offline(Duration::from_secs(60)).await?;
    if let Some(jobs) = jobs {
        jobs.reconcile_worker(index)?;
    }
    println!("{}", serde_json::to_string(&result)?);
    Ok(true)
}

fn verify_ready(engines: &[Engine], jobs: Option<&Jobs>) -> anyhow::Result<()> {
    let mut available = 0;
    for (index, engine) in engines.iter().enumerate() {
        if engine.has_pending_operation()? {
            eprintln!("Ghidra worker {index} has an unresolved durable operation; quarantining");
            continue;
        }
        engine.ensure_worker_ready()?;
        available += 1;
    }
    ensure!(available > 0, "No verified Ghidra worker is available");
    if let Some(jobs) = jobs {
        jobs.reconcile_restart()?;
    }
    Ok(())
}

fn validate_owner_services(
    config: &config::Config,
    supervisor: Option<&Supervisor>,
    jobs: Option<&Jobs>,
) -> anyhow::Result<()> {
    ensure!(
        config.listen.ip().is_loopback() || supervisor.is_some(),
        "Native private deployment requires persistent worker control storage"
    );
    ensure!(
        !config.allow_scripts || jobs.is_some(),
        "Managed script execution requires durable job storage"
    );
    Ok(())
}

// This is an ownership boundary, not a second runtime service: each
// configured owner remains independently optional and is never Panel-backed.
struct OwnerServices {
    engines: Vec<Engine>,
    transfers: Option<Transfers>,
    storage: Option<ProjectStorage>,
    supervisor: Option<Supervisor>,
    settings: Option<SessionSettings>,
    jobs: Option<Jobs>,
}

impl OwnerServices {
    fn open(config: &config::Config) -> anyhow::Result<Self> {
        let engines = configured_engines(config)?;
        let transfers = configured_transfers()?;
        let storage = configured_storage()?;
        let supervisor = configured_supervisor()?;
        let settings = configured_session_settings()?;
        let jobs = configured_jobs(supervisor.clone(), config.allow_scripts)?;
        validate_owner_services(config, supervisor.as_ref(), jobs.as_ref())?;
        let engines = fenced_engines(engines, supervisor.as_ref())?;
        Ok(Self {
            engines,
            transfers,
            storage,
            supervisor,
            settings,
            jobs,
        })
    }

    fn catalog_runtime(&self, scripts: bool) -> CatalogRuntime {
        CatalogRuntime {
            transfers: self.transfers.is_some(),
            storage: self.storage.is_some(),
            management: true,
            supervisor: self.supervisor.is_some(),
            session_settings: self.settings.is_some(),
            jobs: self.jobs.is_some(),
            scripts,
        }
    }

    fn into_handler(
        self,
        projects: ProjectPool,
        catalog: LiveCatalog,
        telemetry: Telemetry,
    ) -> Ghidra {
        Ghidra {
            catalog,
            projects,
            transfers: self.transfers,
            supervisor: self.supervisor,
            session_settings: self.settings,
            jobs: self.jobs,
            telemetry,
            user_guidance: None,
        }
    }

    fn lifecycle(&self, projects: &ProjectPool, telemetry: &Telemetry) -> IdleLifecycle {
        IdleLifecycle::new(
            projects.clone(),
            telemetry.clone(),
            self.settings.as_ref(),
            self.jobs.clone(),
        )
    }

    fn start_queue(&self, projects: &ProjectPool, telemetry: &Telemetry) -> anyhow::Result<()> {
        if let Some(jobs) = &self.jobs {
            jobs.start_queue(projects, telemetry.clone())?;
        }
        Ok(())
    }

    async fn start(self, config: config::Config) -> anyhow::Result<ReadyService> {
        verify_ready(&self.engines, self.jobs.as_ref())?;
        let catalog =
            agreed_catalog(&self.engines, self.catalog_runtime(config.allow_scripts)).await?;
        let projects =
            ProjectPool::connect_with_storage(self.engines.clone(), self.storage.clone()).await?;
        let telemetry = start_telemetry(&config).await?;
        self.start_queue(&projects, &telemetry)?;
        let lifecycle = self.lifecycle(&projects, &telemetry);
        let mut handler = self.into_handler(projects, catalog, telemetry);
        let guidance = configure_guidance(&mut handler, &config.discovery.environment).await?;
        let mut ready = ReadyService::new(config, handler, lifecycle);
        if let Some(admin) = guidance {
            ready.app = ready
                .app
                .merge(admin.router("/internal/ghidra/v1/guidance"));
        }
        Ok(ready)
    }
}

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
            Ok(tools
                .iter()
                .map(|tool| briareus_guidance::help::choice(tool))
                .collect())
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

async fn agreed_catalog(
    engines: &[Engine],
    runtime: CatalogRuntime,
) -> anyhow::Result<LiveCatalog> {
    let mut schemas = Vec::new();
    for engine in engines {
        if !engine.has_pending_operation()? {
            schemas.push(engine.probe_schema().await?);
        }
    }
    let mut schemas = schemas.into_iter();
    let first = schemas
        .next()
        .ok_or_else(|| anyhow::anyhow!("No verified Ghidra worker is available"))?;
    let catalog = runtime.build(first)?;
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
    projects: ProjectPool,
    jobs: Option<Jobs>,
    telemetry: Telemetry,
    idle_stop: watch::Sender<bool>,
    idle_task: Option<tokio::task::JoinHandle<()>>,
}

impl IdleLifecycle {
    fn new(
        projects: ProjectPool,
        telemetry: Telemetry,
        settings: Option<&SessionSettings>,
        jobs: Option<Jobs>,
    ) -> Self {
        let (idle_stop, idle_task) = start_idle_release(&projects, settings);
        Self {
            projects,
            jobs,
            telemetry,
            idle_stop,
            idle_task,
        }
    }

    async fn shutdown(self) {
        // Docker grants three minutes. Reserve 15 seconds for teardown and
        // never allow the job drain plus native saves to exceed that window.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(165);
        let _ = self.idle_stop.send(true);
        if let Some(mut task) = self.idle_task
            && tokio::time::timeout(Duration::from_secs(5), &mut task)
                .await
                .is_err()
        {
            task.abort(); // Unknown native outcomes retain their durable fences.
            let _ = task.await;
        }
        drain_jobs_for_shutdown(self.jobs, deadline).await;
        let shutdown = self.projects.shutdown_sessions_until(deadline).await;
        if shutdown["complete"] != true {
            eprintln!("Ghidra shutdown did not close every session: {}", shutdown);
        }
        let _ = tokio::task::spawn_blocking(move || self.telemetry.shutdown()).await;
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

    async fn shutdown(self) {
        let _ = self.stop.send(true);
        if let Some(task) = self.task {
            let _ = task.await;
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
    fn new(config: config::Config, handler: Ghidra, lifecycle: IdleLifecycle) -> Self {
        let app = private_mcp_router(
            handler,
            config.identity.clone(),
            config.discovery.environment.clone(),
            config.private_http,
        );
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
        let discovery = DiscoveryRegistry::new(
            self.discovery,
            &self.identity,
            &Uuid::new_v4().simple().to_string(),
        )?;
        let listener = tokio::net::TcpListener::bind(self.listen).await?;
        let registration = DiscoveryTask::start(discovery).await?;
        let result = axum::serve(listener, self.app)
            .with_graceful_shutdown(shutdown_signal(self.lifecycle.jobs.clone()))
            .await;
        registration.shutdown().await;
        self.lifecycle.shutdown().await;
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
    if recover_if_requested(&config, &owners.engines, owners.jobs.as_ref()).await? {
        return Ok(());
    }
    owners.start(config).await?.serve().await
}

async fn shutdown_signal(jobs: Option<Jobs>) {
    wait_for_signal().await;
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
