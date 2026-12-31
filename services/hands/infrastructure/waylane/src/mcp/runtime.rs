use super::{STARTUP, WayLaneApi, WayLaneHand, router};
use axum::Router;
use briareus_guidance::Authority;
use briareus_hand_core::{
    DiscoveryConfig, DiscoveryRegistry, ServiceIdentity, Telemetry, TelemetryConfig,
};
use briareus_mcp_runtime::PrivateMcpSettings;
use briareus_provider_accounts::{ProviderAccountStore, ProviderHand};
use std::{
    env,
    net::{IpAddr, SocketAddr},
    sync::Arc,
};
use tokio::sync::watch;
use uuid::Uuid;
const DEFAULT_PORT: u16 = 18081;

fn telemetry_config() -> anyhow::Result<TelemetryConfig> {
    let metric_interval = env::var("OTEL_METRIC_EXPORT_INTERVAL_MS")
        .ok()
        .map(|value| value.parse::<u64>())
        .transpose()?
        .unwrap_or(30_000);
    Ok(TelemetryConfig {
        endpoint: env::var("OTEL_ENDPOINT").unwrap_or_default(),
        bearer_token: env::var("OTEL_BEARER_TOKEN").unwrap_or_default(),
        environment: env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
        service_name: env::var("OTEL_SERVICE_NAME").unwrap_or_else(|_| "briareus-waylane".into()),
        scope: "waylane".into(),
        namespace: env::var("OTEL_NAMESPACE").unwrap_or_else(|_| "briareus".into()),
        metric_interval: std::time::Duration::from_millis(metric_interval),
    })
}

async fn owner_api() -> anyhow::Result<(WayLaneApi<ProviderAccountStore>, Router)> {
    let token = env::var("BRIAREUS_SERVICE_TOKEN").unwrap_or_default();
    let directory = ProviderAccountStore::from_adapter(
        ProviderHand::Waylane,
        &crate::accounts::WayLaneAccounts,
    )
    .await?;
    let management = crate::accounts::management(directory.clone(), &token)?;
    Ok((WayLaneApi::new(directory), management))
}
async fn attach_waylane_guidance(
    server: &mut WayLaneHand<ProviderAccountStore>,
    token: &str,
) -> anyhow::Result<Option<briareus_guidance::admin::GuidanceAdmin>> {
    let guidance = briareus_guidance::admin::GuidanceAdmin::from_environment(
        "waylane_hand",
        token,
        STARTUP,
        include_str!("../SKILL.md"),
        server.guidance_tools(),
    )
    .await?;
    if let Some(admin) = &guidance {
        let authority = Authority::new(
            token,
            &env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
            "waylane",
        )
        .ok_or_else(|| anyhow::anyhow!("WayLane guidance authority unavailable"))?;
        server.user_guidance = Some((admin.repository.clone(), authority));
    }
    Ok(guidance)
}

fn waylane_router(
    server: WayLaneHand<ProviderAccountStore>,
    management: Router,
    guidance: Option<briareus_guidance::admin::GuidanceAdmin>,
) -> Router {
    let settings = PrivateMcpSettings::from_csv(
        env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    );
    let environment = env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default();
    {
        let app = router(server, settings, environment).merge(management);
        if let Some(admin) = guidance {
            app.merge(admin.router("/internal/waylane/v1/guidance"))
        } else {
            app
        }
    }
}

async fn owner_router() -> anyhow::Result<(Router, Telemetry)> {
    let (api, management) = owner_api().await?;
    // The blocking OTLP exporter owns a nested runtime, not a Tokio worker.
    let config = telemetry_config()?;
    let telemetry = tokio::task::spawn_blocking(move || Telemetry::start(config)).await??;
    let mut server = WayLaneHand::new(api, telemetry.clone());
    let token = env::var("BRIAREUS_SERVICE_TOKEN").unwrap_or_default();
    let guidance = attach_waylane_guidance(&mut server, &token).await?;
    Ok((waylane_router(server, management, guidance), telemetry))
}

fn listen_address() -> anyhow::Result<SocketAddr> {
    let port = env::var("PORT")
        .ok()
        .map(|value| value.parse::<u16>())
        .transpose()?
        .unwrap_or(DEFAULT_PORT);
    // Loopback default; an isolated container may explicitly bind privately.
    let host = env::var("BIND_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    Ok(SocketAddr::new(host.parse::<IpAddr>()?, port))
}

fn discovery_config() -> DiscoveryConfig {
    DiscoveryConfig {
        enabled: matches!(
            env::var("RUST_MCP_DISCOVERY_ENABLED").as_deref(),
            Ok("true")
        ),
        valkey_url: env::var("VALKEY_URL").unwrap_or_else(|_| "redis://valkey:6379/0".into()),
        username: env::var("VALKEY_USERNAME").unwrap_or_else(|_| "default".into()),
        password: env::var("VALKEY_PASSWORD").unwrap_or_default(),
        namespace: env::var("VALKEY_NAMESPACE").unwrap_or_else(|_| "briareus:v1".into()),
        environment: env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
    }
}

fn configured_discovery() -> anyhow::Result<Option<DiscoveryRegistry>> {
    let identity = ServiceIdentity::new("waylane", "WayLane", "infrastructure")?;
    let instance = Uuid::new_v4().simple().to_string();
    Ok(DiscoveryRegistry::new(
        discovery_config(),
        &identity,
        &instance,
    )?)
}

async fn serve_app(app: Router, address: SocketAddr, telemetry: Telemetry) -> anyhow::Result<()> {
    let discovery = configured_discovery()?;
    let (stop, receiver) = watch::channel(false);
    let registration = if let Some(discovery) = discovery {
        discovery.announce().await?;
        Some(Arc::new(discovery).launch(receiver))
    } else {
        None
    };
    let listener = tokio::net::TcpListener::bind(address).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    let _ = stop.send(true);
    if let Some(registration) = registration {
        let _ = registration.await;
    }
    let _ = tokio::task::spawn_blocking(move || telemetry.shutdown()).await;
    Ok(())
}

pub async fn run() -> anyhow::Result<()> {
    let (app, telemetry) = owner_router().await?;
    let address = listen_address()?;
    serve_app(app, address, telemetry).await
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
