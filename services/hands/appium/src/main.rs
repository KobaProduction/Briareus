//! Private, native Rust Appium/WebDriver MCP Hand. Appium Server and mobile
//! drivers live on the operator's Windows/macOS device hosts, never here.
use axum::Router;
use briareus_appium::{
    Error,
    engine::HttpFactory,
    mcp::Mobile,
    profiles::Profiles,
    registry::{Management, RegistryStore},
    sessions::Sessions,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_service_discovery_rs::{DiscoveryConfig, DiscoveryRegistry, ServiceIdentity};
use std::{env, path::PathBuf, sync::Arc};
use tokio::sync::watch;
use uuid::Uuid;

fn read(key: &str, fallback: &str) -> String {
    env::var(key).unwrap_or_else(|_| fallback.into())
}
fn flag(key: &str, fallback: bool) -> Result<bool, Error> {
    match read(key, if fallback { "true" } else { "false" }).as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(Error::Configuration),
    }
}
type RuntimeError = Box<dyn std::error::Error>;

async fn load_admin(
    token: &str,
) -> Result<Option<briareus_guidance::admin::GuidanceAdmin>, RuntimeError> {
    let tools = briareus_appium::mcp::mobile_tool_catalog()
        .iter()
        .map(briareus_guidance::help::choice)
        .collect();
    briareus_guidance::admin::GuidanceAdmin::from_environment(
        "appium_hand",
        token,
        "Call get_help for Appium guidance.",
        include_str!("SKILL.md"),
        tools,
    )
    .await
    .map_err(Into::into)
}

async fn prepare_guidance(
    token: &str,
    registry: &RegistryStore,
) -> Result<
    Option<(
        briareus_guidance::storage::GuidanceRepository,
        briareus_guidance::Authority,
        Router,
    )>,
    RuntimeError,
> {
    // The SQLite test registry has no node PostgreSQL pool.
    if registry.guidance_pool().is_none() {
        return Ok(None);
    }
    let Some(admin) = load_admin(token).await? else {
        return Ok(None);
    };
    let authority = briareus_guidance::Authority::new(
        token,
        &read("DEPLOYMENT_ENVIRONMENT", "local"),
        "appium",
    )
    .ok_or(Error::Configuration)?;
    Ok(Some((
        admin.repository.clone(),
        authority,
        admin.router("/internal/appium/v1/guidance"),
    )))
}

fn sessions_for(
    registry: &RegistryStore,
    profiles: Profiles,
) -> Result<Arc<Sessions<HttpFactory>>, RuntimeError> {
    let path = env::var_os("APPIUM_STATE_PATH").ok_or(Error::Configuration)?;
    Ok(Arc::new(
        Sessions::with_state_file(profiles, HttpFactory, PathBuf::from(path))?
            .with_probe_registry(registry.clone()),
    ))
}

async fn hand_services() -> Result<(Mobile<HttpFactory>, Router), RuntimeError> {
    let (registry, snapshot) = RegistryStore::from_env()
        .await
        .map_err(|_| Error::Configuration)?;
    let profiles = Profiles::parse(&serde_json::to_string(&snapshot.profiles)?)?;
    let sessions = sessions_for(&registry, profiles)?;
    let token = env::var("BRIAREUS_SERVICE_TOKEN").map_err(|_| Error::Configuration)?;
    let guidance = prepare_guidance(&token, &registry).await?;
    let management = Management::new(registry, sessions.clone())
        .router(&token)
        .map_err(|_| Error::Configuration)?;
    Ok(match guidance {
        Some((repository, authority, admin)) => (
            Mobile::from_shared(sessions).with_guidance(repository, authority),
            management.merge(admin),
        ),
        None => (Mobile::from_shared(sessions), management),
    })
}

async fn listener() -> Result<tokio::net::TcpListener, RuntimeError> {
    let port = read("PORT", "8000")
        .parse::<u16>()
        .map_err(|_| Error::Configuration)?;
    let host = read("BIND_HOST", "127.0.0.1");
    Ok(tokio::net::TcpListener::bind((host.as_str(), port)).await?)
}

fn discovery_settings(environment: String) -> Result<DiscoveryConfig, Error> {
    Ok(DiscoveryConfig {
        enabled: flag("RUST_MCP_DISCOVERY_ENABLED", false)?,
        valkey_url: read("VALKEY_URL", "redis://valkey:6379/0"),
        username: read("VALKEY_USERNAME", "default"),
        password: read("VALKEY_PASSWORD", ""),
        namespace: read("VALKEY_NAMESPACE", "briareus:v1"),
        environment,
    })
}

fn private_settings() -> PrivateMcpSettings {
    PrivateMcpSettings::from_csv(
        env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    )
}

fn build_app(
    hand: Mobile<HttpFactory>,
    management: Router,
) -> Result<(Router, Option<DiscoveryRegistry>), RuntimeError> {
    let environment = read("DEPLOYMENT_ENVIRONMENT", "local");
    let identity = ServiceIdentity::new("appium", "Appium", "virtualization")?;
    let discovery = DiscoveryRegistry::new(
        discovery_settings(environment.clone())?,
        &identity,
        &Uuid::new_v4().simple().to_string(),
    )?;
    let app = private_mcp_router(hand, identity, environment, private_settings());
    Ok((app.merge(management), discovery))
}

async fn serve_app(
    listener: tokio::net::TcpListener,
    app: Router,
    discovery: Option<DiscoveryRegistry>,
) -> Result<(), RuntimeError> {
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
    result?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), RuntimeError> {
    let (hand, management) = hand_services().await?;
    let listener = listener().await?;
    let (app, discovery) = build_app(hand, management)?;
    serve_app(listener, app, discovery).await
}
async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = term.recv() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
