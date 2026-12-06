use anyhow::{Result, ensure};
use briareus_hand_core::{
    AuditReporter, AuditReporterConfig, DiscoveryConfig, DiscoveryRegistry, Telemetry,
    TelemetryConfig,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_server::{
    git_push,
    jobs::Jobs,
    mcp::Hand,
    process::ProcessRuntime,
    settings::Settings,
    terminal::{GitGuidance, PolicyClient},
    workspace::Workspace,
};
use briareus_service_discovery_rs::DiscoveryReader;
use std::{env, net::SocketAddr, sync::Arc, time::Duration};
use tokio::sync::watch;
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
#[tokio::main]
async fn main() -> Result<()> {
    let settings = Settings::from_env()?;
    let runtime = ProcessRuntime::new(Workspace::new(&settings.workspace_root)?, settings)?;
    let jobs = Jobs::open(runtime.clone())?;
    let environment = read("DEPLOYMENT_ENVIRONMENT", "");
    let panel = read("CONTROL_PANEL_URL", "http://control-panel-api:8000");
    let token = read("BRIAREUS_SERVICE_TOKEN", "");
    ensure!(!token.is_empty(), "BRIAREUS_SERVICE_TOKEN is required");
    let mut policy = PolicyClient::new(&panel, &token)?;
    let cache_password = read("VALKEY_PASSWORD", "");
    if !cache_password.is_empty() {
        let seconds = |key: &str, default: &str, min: f64, max: f64| -> Result<Duration> {
            let value: f64 = read(key, default)
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid {key}"))?;
            ensure!((min..=max).contains(&value), "invalid {key} range");
            Ok(Duration::from_secs_f64(value))
        };
        policy = policy.with_cache(briareus_cache::CacheReader::new(
            briareus_cache::CacheSettings {
                url: read("VALKEY_URL", "redis://valkey:6379/0"),
                username: read("VALKEY_USERNAME", "default"),
                password: cache_password,
                namespace: read("VALKEY_NAMESPACE", "briareus:v1"),
                connect_timeout: seconds("VALKEY_CONNECT_TIMEOUT_SECONDS", "0.15", 0.01, 5.0)?,
                socket_timeout: seconds("VALKEY_SOCKET_TIMEOUT_SECONDS", "0.25", 0.01, 5.0)?,
                failure_backoff: seconds("VALKEY_FAILURE_BACKOFF_SECONDS", "5", 0.1, 60.0)?,
            },
        )?);
    }
    let audit = AuditReporter::start(
        &panel,
        &token,
        AuditReporterConfig {
            enabled: flag("RUST_MCP_AUDIT_ENABLED", false)?,
            queue_capacity: number("RUST_MCP_AUDIT_QUEUE_ENTRIES", 64, 1, 256)? as usize,
        },
    )?;
    let config = TelemetryConfig {
        endpoint: read("OTEL_ENDPOINT", ""),
        bearer_token: read("OTEL_BEARER_TOKEN", ""),
        environment: environment.clone(),
        service_name: read("OTEL_SERVICE_NAME", "briareus-server"),
        scope: "server".into(),
        namespace: read("OTEL_NAMESPACE", "briareus"),
        metric_interval: Duration::from_millis(number(
            "OTEL_METRIC_EXPORT_INTERVAL_MS",
            30000,
            1,
            u64::MAX,
        )?),
    };
    let telemetry = tokio::task::spawn_blocking(move || Telemetry::start(config)).await??;
    // Public route and stable service identity come from the canonical catalog.
    let identity = briareus_service_catalog::builtin_services()?
        .into_iter()
        .find(|service| service.id == "server")
        .ok_or_else(|| anyhow::anyhow!("Server catalog identity missing"))?;
    let config = DiscoveryConfig {
        enabled: flag("RUST_MCP_DISCOVERY_ENABLED", false)?,
        valkey_url: read("VALKEY_URL", "redis://valkey:6379/0"),
        username: read("VALKEY_USERNAME", "default"),
        password: read("VALKEY_PASSWORD", ""),
        namespace: read("VALKEY_NAMESPACE", "briareus:v1"),
        environment: environment.clone(),
    };
    let reader = if config.enabled {
        Some(DiscoveryReader::new(&config)?)
    } else {
        None
    };
    let guidance = GitGuidance::new(reader, environment.clone())?;
    let discovery =
        DiscoveryRegistry::new(config, &identity, &Uuid::new_v4().simple().to_string())?;
    let mut settings = PrivateMcpSettings::from_csv(
        env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    );
    if !settings
        .allowed_hosts
        .iter()
        .any(|h| h == "server-mcp-hand:*")
    {
        settings.allowed_hosts.push("server-mcp-hand:*".into());
    }
    let app = private_mcp_router(
        Hand {
            jobs: jobs.clone(),
            policy: policy.clone(),
            guidance,
            audit: audit.clone(),
            telemetry: telemetry.clone(),
            version: version(),
        },
        identity,
        environment,
        settings,
    )
    .merge(git_push::router(runtime.clone(), policy, &token));
    let listen: SocketAddr = format!(
        "{}:{}",
        read("BIND_HOST", "127.0.0.1"),
        number("PORT", 8000, 1, 65535)?
    )
    .parse()?;
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let (stop, receiver) = watch::channel(false);
    let mut cache_stop = receiver.clone();
    let registration = if let Some(discovery) = discovery {
        discovery.announce().await?;
        Some(Arc::new(discovery).launch(receiver))
    } else {
        None
    };
    let retention = runtime.settings.auto_cleanup_enabled.then(|| {
        tokio::spawn({
            let jobs = jobs.clone();
            let settings = runtime.settings.clone();
            async move {
                loop {
                    let jobs = jobs.clone();
                    let hours = settings.job_retention_hours;
                    let batch = settings.cleanup_batch_size;
                    if !matches!(
                        tokio::task::spawn_blocking(move || jobs.cleanup(hours, false, batch))
                            .await,
                        Ok(Ok(_))
                    ) {
                        eprintln!("Server automatic retention cleanup failed");
                    }
                    tokio::time::sleep(settings.cleanup_interval).await;
                }
            }
        })
    });
    let build_cache_retention = if runtime.settings.build_cache_cleanup_enabled {
        runtime.settings.cache_root.clone().map(|cache| {
            let projects = runtime.workspace.root().join("projects");
            let policy = runtime.settings.build_cache_retention;
            let interval = runtime.settings.build_cache_cleanup_interval;
            tokio::spawn(async move {
                // A separate maintenance pass never consumes a terminal job
                // slot or requires a new MCP tool. Do not interrupt a deletion
                // in progress during an orderly shutdown.
                loop {
                    if *cache_stop.borrow() { break; }
                    let (cache, projects) = (cache.clone(), projects.clone());
                    match tokio::task::spawn_blocking(move ||
                        briareus_server::cache_ownership::prune(&cache, &projects, policy, true)
                    ).await {
                        Ok(Ok(report)) => {
                            if report.removed > 0 || report.errors > 0 || !report.recovery_directories.is_empty() || report.below_soft_budget {
                                eprintln!("Server build-cache cleanup: removed={} allocated_bytes={} available_bytes={} below_soft_budget={} recovery={} errors={}",
                                    report.removed, report.allocated_bytes, report.available_bytes_after,
                                    report.below_soft_budget, report.recovery_directories.len(), report.errors);
                            }
                        }
                        _ => eprintln!("Server build-cache cleanup skipped: safety check failed"),
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(interval) => {},
                        _ = cache_stop.changed() => break,
                    }
                }
            })
        })
    } else {
        None
    };
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await;
    if let Some(task) = retention {
        task.abort();
        let _ = task.await;
    }
    for record in jobs.records()? {
        if matches!(record.state.as_str(), "running" | "cancelling") {
            let _ = jobs.cancel(&record.job_id, 1.0).await;
        }
    }
    let _ = stop.send(true);
    if let Some(task) = build_cache_retention {
        let _ = task.await;
    }
    if let Some(registration) = registration {
        let _ = registration.await;
    }
    if !audit.flush(Duration::from_secs(3)).await {
        eprintln!("Server audit flush incomplete");
    }
    let _ = tokio::task::spawn_blocking(move || telemetry.shutdown()).await;
    result?;
    Ok(())
}
async fn shutdown_signal() {
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
    } else {
        let _ = tokio::signal::ctrl_c().await;
    }
}
