use anyhow::{Result, ensure};
use axum::Router;
use briareus_hand_core::{
    DiscoveryConfig, DiscoveryRegistry, ServiceIdentity, Telemetry, TelemetryConfig,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_server::{
    git_push,
    jobs::Jobs,
    mcp::Hand,
    owner_policy,
    process::ProcessRuntime,
    settings::Settings,
    terminal::{GitGuidance, OwnerPolicyReader},
    workspace::Workspace,
};
use briareus_service_discovery_rs::DiscoveryReader;
use std::{env, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};
use tokio::{sync::watch, task::JoinHandle};
use uuid::Uuid;
fn read(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}
fn number(key: &str, default: u64, min: u64, max: u64) -> Result<u64> {
    let value: u64 = read(key, &default.to_string())
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid {key}"))?;
    ensure!((min..=max).contains(&value), "invalid {key} range");
    Ok(value)
}
fn flag(key: &str, default: bool) -> Result<bool> {
    match read(key, if default { "true" } else { "false" }).as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => anyhow::bail!("invalid {key}"),
    }
}
fn version() -> String {
    let revision = read("SOURCE_COMMIT", "");
    let revision = revision.trim();
    if (7..=40).contains(&revision.len()) && revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        format!(
            "git-{}",
            revision[..revision.len().min(12)].to_ascii_lowercase()
        )
    } else {
        env!("SERVER_FINGERPRINT").into()
    }
}
fn telemetry_config(environment: &str) -> Result<TelemetryConfig> {
    Ok(TelemetryConfig {
        endpoint: read("OTEL_ENDPOINT", ""),
        bearer_token: read("OTEL_BEARER_TOKEN", ""),
        environment: environment.into(),
        service_name: read("OTEL_SERVICE_NAME", "briareus-server"),
        scope: "server".into(),
        namespace: read("OTEL_NAMESPACE", "briareus"),
        metric_interval: Duration::from_millis(number(
            "OTEL_METRIC_EXPORT_INTERVAL_MS",
            30000,
            1,
            u64::MAX,
        )?),
    })
}

fn server_identity() -> Result<briareus_hand_core::ServiceIdentity> {
    briareus_service_catalog::builtin_services()?
        .into_iter()
        .find(|service| service.id == "server")
        .ok_or_else(|| anyhow::anyhow!("Server catalog identity missing"))
}

fn discovery_config(environment: &str) -> Result<DiscoveryConfig> {
    Ok(DiscoveryConfig {
        enabled: flag("RUST_MCP_DISCOVERY_ENABLED", false)?,
        valkey_url: read("VALKEY_URL", "redis://valkey:6379/0"),
        username: read("VALKEY_USERNAME", "default"),
        password: read("VALKEY_PASSWORD", ""),
        namespace: read("VALKEY_NAMESPACE", "briareus:v1"),
        environment: environment.into(),
    })
}

fn configured_private_http() -> PrivateMcpSettings {
    let mut settings = PrivateMcpSettings::from_csv(
        env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    );
    if !settings
        .allowed_hosts
        .iter()
        .any(|host| host == "server-mcp-hand:*")
    {
        settings.allowed_hosts.push("server-mcp-hand:*".into());
    }
    settings
}

fn listen_address() -> Result<SocketAddr> {
    Ok(format!(
        "{}:{}",
        read("BIND_HOST", "127.0.0.1"),
        number("PORT", 8000, 1, 65535)?
    )
    .parse()?)
}

async fn start_telemetry(environment: &str) -> Result<Telemetry> {
    let config = telemetry_config(environment)?;
    Ok(tokio::task::spawn_blocking(move || Telemetry::start(config)).await??)
}

// The Control Panel is a private administrative client, not required for
// runtime authorization: owner policy is read directly from Server storage.
struct OwnerControls {
    token: String,
    policy: OwnerPolicyReader,
    management: Router,
}

impl OwnerControls {
    async fn open(token: String) -> Result<Self> {
        ensure!(!token.is_empty(), "BRIAREUS_SERVICE_TOKEN is required");
        let owner = owner_policy::Store::from_env().await?;
        let management = owner_policy::router(owner.clone(), &token)?;
        Ok(Self {
            token,
            policy: OwnerPolicyReader::owned(owner),
            management,
        })
    }
}

struct ServerRoutes {
    identity: ServiceIdentity,
    environment: String,
    owner: OwnerControls,
    guidance: GitGuidance,
    discovery: Option<DiscoveryRegistry>,
}

impl ServerRoutes {
    fn open(environment: String, owner: OwnerControls) -> Result<Self> {
        let identity = server_identity()?;
        let config = discovery_config(&environment)?;
        let reader = if config.enabled {
            Some(DiscoveryReader::new(&config)?)
        } else {
            None
        };
        let guidance = GitGuidance::new(reader, environment.clone())?;
        let discovery =
            DiscoveryRegistry::new(config, &identity, &Uuid::new_v4().simple().to_string())?;
        Ok(Self {
            identity,
            environment,
            owner,
            guidance,
            discovery,
        })
    }

    fn handler(&self, jobs: &Jobs, telemetry: &Telemetry) -> Hand {
        Hand {
            jobs: jobs.clone(),
            policy: self.owner.policy.clone(),
            guidance: self.guidance.clone(),
            telemetry: telemetry.clone(),
            version: version(),
            user_guidance: None,
        }
    }

    async fn mount(
        self,
        runtime: &ProcessRuntime,
        jobs: &Jobs,
        telemetry: &Telemetry,
    ) -> Result<(Router, Option<DiscoveryRegistry>)> {
        let mut handler = self.handler(jobs, telemetry);
        let guidance_router =
            mount_guidance(&mut handler, &self.owner.token, &self.environment).await?;
        let app = compose_server_app(
            handler,
            self.identity,
            self.environment,
            self.owner,
            (runtime, guidance_router),
        );
        Ok((app, self.discovery))
    }
}

fn compose_server_app(
    handler: briareus_server::mcp::Hand,
    identity: ServiceIdentity,
    environment: String,
    owner: OwnerControls,
    runtime: (&ProcessRuntime, Option<Router>),
) -> Router {
    let (runtime, guidance_router) = runtime;
    let OwnerControls {
        token,
        policy,
        management,
    } = owner;
    let app = private_mcp_router(handler, identity, environment, configured_private_http())
        .merge(git_push::router(runtime.clone(), policy, &token))
        .merge(management);
    let app = if let Some(admin) = guidance_router {
        app.merge(admin)
    } else {
        app
    };
    app
}

async fn server_guidance_admin(
    token: &str,
) -> Result<Option<briareus_guidance::admin::GuidanceAdmin>> {
    let guide_tools = briareus_server::mcp::catalog()
        .iter()
        .map(|tool| briareus_guidance::help::choice(&tool))
        .collect();
    let guidance = briareus_guidance::admin::GuidanceAdmin::from_environment(
        "server_hand",
        token,
        "Call get_help for Server workflow guidance.",
        include_str!("skills/server-project-workflow/SKILL.md"),
        guide_tools,
    )
    .await?;
    Ok(guidance)
}

async fn mount_guidance(
    handler: &mut briareus_server::mcp::Hand,
    token: &str,
    environment: &str,
) -> Result<Option<Router>> {
    let guidance = server_guidance_admin(token).await?;
    let guidance_router = guidance
        .as_ref()
        .map(|admin| admin.clone().router("/internal/server/v1/guidance"));
    if let Some(admin) = &guidance {
        let authority = briareus_guidance::Authority::new(token, environment, "server")
            .ok_or_else(|| anyhow::anyhow!("Server guidance authority unavailable"))?;
        handler.user_guidance = Some((admin.repository.clone(), authority));
    }
    Ok(guidance_router)
}

struct ReadyServer {
    runtime: ProcessRuntime,
    jobs: Jobs,
    telemetry: Telemetry,
    app: Router,
    discovery: Option<DiscoveryRegistry>,
}

impl ReadyServer {
    async fn open() -> Result<Self> {
        let settings = Settings::from_env()?;
        let runtime = ProcessRuntime::new(Workspace::new(&settings.workspace_root)?, settings)?;
        let jobs = Jobs::open(runtime.clone())?;
        let environment = read("DEPLOYMENT_ENVIRONMENT", "");
        let token = read("BRIAREUS_SERVICE_TOKEN", "");
        let owner = OwnerControls::open(token).await?;
        let telemetry = start_telemetry(&environment).await?;
        let routes = ServerRoutes::open(environment, owner)?;
        let (app, discovery) = routes.mount(&runtime, &jobs, &telemetry).await?;
        Ok(Self {
            runtime,
            jobs,
            telemetry,
            app,
            discovery,
        })
    }

    async fn serve(self) -> Result<()> {
        let listener = tokio::net::TcpListener::bind(listen_address()?).await?;
        let maintenance =
            ServerMaintenance::start(&self.runtime, &self.jobs, self.discovery).await?;
        let result = axum::serve(listener, self.app)
            .with_graceful_shutdown(shutdown_signal())
            .await;
        maintenance.finish(&self.jobs).await?;
        let _ = tokio::task::spawn_blocking(move || self.telemetry.shutdown()).await;
        result?;
        Ok(())
    }
}

async fn job_retention_loop(jobs: Jobs, settings: Arc<Settings>) {
    loop {
        let jobs = jobs.clone();
        let hours = settings.job_retention_hours;
        let batch = settings.cleanup_batch_size;
        if !matches!(
            tokio::task::spawn_blocking(move || jobs.cleanup(hours, false, batch)).await,
            Ok(Ok(_))
        ) {
            eprintln!("Server automatic retention cleanup failed");
        }
        tokio::time::sleep(settings.cleanup_interval).await;
    }
}

fn start_job_retention(runtime: &ProcessRuntime, jobs: &Jobs) -> Option<JoinHandle<()>> {
    runtime
        .settings
        .auto_cleanup_enabled
        .then(|| tokio::spawn(job_retention_loop(jobs.clone(), runtime.settings.clone())))
}

fn report_cache_cleanup(report: &briareus_server::cache_ownership::Report) {
    if report.removed == 0
        && report.errors == 0
        && report.recovery_directories.is_empty()
        && !report.below_soft_budget
    {
        return;
    }
    eprintln!(
        "Server build-cache cleanup: removed={} allocated_bytes={} available_bytes={} below_soft_budget={} recovery={} errors={}",
        report.removed,
        report.allocated_bytes,
        report.available_bytes_after,
        report.below_soft_budget,
        report.recovery_directories.len(),
        report.errors,
    );
}

async fn prune_cache_once(
    cache: PathBuf,
    projects: PathBuf,
    policy: briareus_server::cache_ownership::RetentionPolicy,
) -> Result<()> {
    let report = tokio::task::spawn_blocking(move || {
        briareus_server::cache_ownership::prune(&cache, &projects, policy, true)
    })
    .await??;
    report_cache_cleanup(&report);
    Ok(())
}

async fn build_cache_retention_loop(
    cache: PathBuf,
    projects: PathBuf,
    policy: briareus_server::cache_ownership::RetentionPolicy,
    interval: Duration,
    mut stop: watch::Receiver<bool>,
) {
    // Never consume an MCP job slot, and finish a started deletion on shutdown.
    loop {
        if *stop.borrow() {
            break;
        }
        if prune_cache_once(cache.clone(), projects.clone(), policy)
            .await
            .is_err()
        {
            eprintln!("Server build-cache cleanup skipped: safety check failed");
        }
        tokio::select! {
            _ = tokio::time::sleep(interval) => {},
            _ = stop.changed() => break,
        }
    }
}

fn start_build_cache_retention(
    runtime: &ProcessRuntime,
    stop: watch::Receiver<bool>,
) -> Option<JoinHandle<()>> {
    if !runtime.settings.build_cache_cleanup_enabled {
        return None;
    }
    let cache = runtime.settings.cache_root.clone()?;
    let projects = runtime.workspace.root().join("projects");
    let policy = runtime.settings.build_cache_retention;
    let interval = runtime.settings.build_cache_cleanup_interval;
    Some(tokio::spawn(build_cache_retention_loop(
        cache, projects, policy, interval, stop,
    )))
}

struct ServerMaintenance {
    stop: watch::Sender<bool>,
    registration: Option<JoinHandle<()>>,
    retention: Option<JoinHandle<()>>,
    build_cache_retention: Option<JoinHandle<()>>,
}

impl ServerMaintenance {
    async fn start(
        runtime: &ProcessRuntime,
        jobs: &Jobs,
        discovery: Option<DiscoveryRegistry>,
    ) -> Result<Self> {
        let (stop, receiver) = watch::channel(false);
        let registration = if let Some(discovery) = discovery {
            discovery.announce().await?;
            Some(Arc::new(discovery).launch(receiver.clone()))
        } else {
            None
        };
        let retention = start_job_retention(runtime, jobs);
        let build_cache_retention = start_build_cache_retention(runtime, receiver);
        Ok(Self {
            stop,
            registration,
            retention,
            build_cache_retention,
        })
    }

    async fn finish(self, jobs: &Jobs) -> Result<()> {
        if let Some(task) = self.retention {
            task.abort();
            let _ = task.await;
        }
        for record in jobs.records()? {
            if matches!(record.state.as_str(), "running" | "cancelling") {
                let _ = jobs.cancel(&record.job_id, 1.0).await;
            }
        }
        let _ = self.stop.send(true);
        if let Some(task) = self.build_cache_retention {
            let _ = task.await;
        }
        if let Some(registration) = self.registration {
            let _ = registration.await;
        }
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    ReadyServer::open().await?.serve().await
}

async fn shutdown_signal() {
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
    } else {
        let _ = tokio::signal::ctrl_c().await;
    }
}
